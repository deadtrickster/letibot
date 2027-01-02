//! Where a folder's daemon lives, and how to start one, from a head. A session must live in the
//! folder's existing daemon, or two daemons interleave one transcript. A port of the launcher's
//! paths: socket `<rundir>/<sha256(workspace)[..12]>.sock`, store `$LETIBOT_STORE` or the config dir.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex};

use letibot_tools::builtins::task::Placement;

/// The name a head attaches under - a fact of the daemon's log, so it is the bridge's own and
/// not a guess: `HeadAttached`/`HeadDetached` name it. It is also the mark the session list
/// groups by, so a conversation a package started is drawn under `packages`.
pub const IDENTITY: &str = letibot_sessionlog::MCP_IDENTITY;

/// The handshake kind this head sends. The protocol's vocabulary is `tui`, `remote`, `flowy`,
/// `acp`, `chat`; a program holding a session is `remote`, which is what its own doc calls a head
/// that is not a terminal. A person's window at the head API is `chat`, not this.
pub const HEAD_KIND: &str = "remote";

/// The directory the runtime files live in: `$XDG_RUNTIME_DIR/letibot`, else
/// `/run/user/<uid>/letibot` on Linux and the per-user temp dir on macOS - `launcher::rundir`'s
/// rule, asked of the system rather than read from `$TMPDIR`.
pub fn rundir() -> PathBuf {
    let base = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => fallback_runtime_base(),
    };
    base.join("letibot")
}

#[cfg(not(target_os = "macos"))]
fn fallback_runtime_base() -> PathBuf {
    // SAFETY: getuid cannot fail.
    PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
}

#[cfg(target_os = "macos")]
fn fallback_runtime_base() -> PathBuf {
    let mut buf = vec![0u8; 1024];
    // SAFETY: `confstr` writes at most `buf.len()` bytes and returns how many.
    let n = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
        )
    };
    if n == 0 || n > buf.len() {
        return std::env::temp_dir();
    }
    buf.truncate(n - 1);
    PathBuf::from(String::from_utf8_lossy(&buf).into_owned())
}

/// The key a workspace hashes to: the first twelve hex characters of its SHA-256, over
/// the path with nothing added - the shell writes `printf '%s' "$WORKSPACE" | sha12`, and a
/// trailing newline here would name a different socket for every folder.
pub fn key(workspace: &Path) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(workspace.as_os_str().as_encoded_bytes());
    let digest = h.finalize();
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// A folder's daemon: what it is called, where it listens, and where it writes its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Daemon {
    /// The workspace the key was taken from - the git toplevel, as the launcher resolves
    /// it, because `letibot` in a subdirectory joins the repository's daemon.
    pub workspace: PathBuf,
    pub key: String,
    pub socket: PathBuf,
    pub log: PathBuf,
    /// Where the daemon keeps transcripts. `$LETIBOT_STORE` wins, as it does in the shell.
    pub store: PathBuf,
    /// Where this daemon's tools run - the record it wrote beside its socket
    /// ([`letibot_sessionlog::placement`]), so this is the daemon's own answer. `None` is
    /// *nothing is known*, never *local*: see [`ensure_here`], which refuses rather than guesses.
    pub placement: Option<Placement>,
    /// True when THIS call started the daemon, so the answer can say so - a bridge that
    /// claimed to have started a daemon somebody else's process was already serving would
    /// be describing the wrong process.
    pub started: bool,
}

/// `$HOME`, or a refusal rather than a path spelled `~`.
/// The store a daemon is handed: `$LETIBOT_STORE`, else the data directory. A DATA DIRECTORY,
/// not `sessions.db`: the daemon opens `shared.db` and `projects/<key>.db` under it.
pub(crate) fn default_store() -> Result<PathBuf, String> {
    match std::env::var_os("LETIBOT_STORE") {
        Some(s) if !s.is_empty() => Ok(PathBuf::from(s)),
        _ => Ok(store_in(&data_dir()?)),
    }
}

/// The daemon's data directory, as `letibot_tools::lifecycle::data_dir` reads it:
/// `$XDG_DATA_HOME/letibot` first, so a run with its own data home never reaches the operator's.
fn data_dir() -> Result<PathBuf, String> {
    data_dir_of(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
}

fn data_dir_of(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Result<PathBuf, String> {
    let env = letibot_paths::Env {
        xdg_config_home: None,
        xdg_data_home: xdg,
        home,
    };
    letibot_paths::data_dir_in(&env)
        .ok_or_else(|| "no $HOME: the store has no default without one".to_string())
}

fn home() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "no $HOME: the store and the log have no default without one".to_string())
}

/// The workspace a path belongs to, as the launcher resolves it: the git toplevel when the
/// path is inside a checkout, else the path itself. A path that does not exist is refused by
/// name rather than hashed: an empty workspace is a socket key everything shares.
pub fn workspace_of(worktree: &Path) -> Result<PathBuf, String> {
    let dir =
        std::fs::canonicalize(worktree).map_err(|e| format!("{}: {e}", worktree.display()))?;
    let out = Command::new("git")
        .arg("-C")
        .arg(&dir)
        .args(["rev-parse", "--show-toplevel"])
        .stdin(Stdio::null())
        .output();
    if let Ok(out) = out
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !text.is_empty()
            && let Ok(top) = std::fs::canonicalize(&text)
        {
            return Ok(top);
        }
    }
    Ok(dir)
}

/// The socket a key names under a rundir - one spelling, so `resolve` and the test that
/// pins the rule cannot drift.
pub(crate) fn socket_in(rundir: &Path, key: &str) -> PathBuf {
    rundir.join(format!("{key}.sock"))
}

/// The record beside the socket: what this folder's daemon is. A socket names a hash
/// and nothing else - not the folder, not the role - so the record is the one place those facts
/// exist, and the shell reads it with `sed`: a flat object, `pid` as a NUMBER, named `<key>.json`.
fn write_record(d: &Daemon, pid: u32, model: Option<&str>) -> std::io::Result<PathBuf> {
    // What answers the turns, in one spelling: a bare door name is the door and the model it
    // sends, so a record that said `deepseek` never says which model that was.
    let answers = match model {
        Some(m)
            if letibot_harnessd::claude_engine::Choice::parse(m.trim()).is_some()
                || letibot_harnessd::codex_engine::Choice::parse(m.trim()).is_some() =>
        {
            m.trim().to_string()
        }
        Some(m) => match letibot_harnessd::slash::model_named(m, None) {
            letibot_harnessd::slash::Named::Door { name, model, .. } => format!("{name}/{model}"),
            letibot_harnessd::slash::Named::Unknown { .. } => m.to_string(),
            // No one answer: the record says what the caller wrote, as an unknown pair does.
            letibot_harnessd::slash::Named::Ambiguous { .. } => m.to_string(),
            letibot_harnessd::slash::Named::Local { .. } => String::new(),
        },
        None => String::new(),
    };
    // `role` is the seat `daemon_args` starts, and `dialect` is empty because this bridge
    // does not decide one - the daemon reads it from its model. An empty field is what the shell
    // writes for a fact it does not have, and its readers treat it as absent.
    let record = serde_json::json!({
        "workspace": d.workspace.display().to_string(),
        "socket": d.socket.display().to_string(),
        "pid": pid,
        "role": "leticode",
        "model": model.unwrap_or_default(),
        "answers": answers,
        "dialect": "",
        "bash": true,
        "started": rfc3339_utc_now(),
    });
    let path = d
        .socket
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!("{}.json", d.key));
    // Written whole, through a temp name and a rename, so a launcher reading the glob at
    // the same moment sees the old file or the new one and never half of either.
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string(&record).unwrap_or_default())?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// RFC3339 UTC to the second, with no `chrono`: this crate pulls nothing it does not need.
fn rfc3339_utc_now() -> String {
    rfc3339_utc(std::time::SystemTime::now())
}

pub(crate) fn rfc3339_utc(at: std::time::SystemTime) -> String {
    let secs = at
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil from days (Howard Hinnant's algorithm), the same one `flowy::seat` uses.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// The daemon for a workspace, without asking whether it is up.
pub fn resolve(workspace: &Path) -> Result<Daemon, String> {
    let workspace = workspace_of(workspace)?;
    let key = key(&workspace);
    // `$LETIBOT_SOCKET` is authoritative when set, exactly as in the shell: it is how a
    // test - or a second head on the same folder - names a daemon the hash does not.
    let socket = match std::env::var_os("LETIBOT_SOCKET") {
        Some(s) if !s.is_empty() => PathBuf::from(s),
        _ => socket_in(&rundir(), &key),
    };
    let log = match std::env::var_os("LETIBOT_LOG") {
        Some(s) if !s.is_empty() => PathBuf::from(s),
        _ => home()?.join("logs").join(format!("harnessd-{key}.log")),
    };
    let store = default_store()?;
    // The daemon's own record, with its socket's identity in it: a record left by a daemon that
    // is gone answers nothing, which the caller must treat as *unknown*.
    let placement =
        letibot_sessionlog::placement::read(&socket).and_then(|s| Placement::parse(&s).ok());
    Ok(Daemon {
        workspace,
        key,
        socket,
        log,
        store,
        placement,
        started: false,
    })
}

/// Where a daemon ALREADY serving this folder says its tools run, or `None` when nothing is up
/// there or its record is not this socket's. Asked by a start that was given no placement: a
/// seat joining a daemon runs where that daemon's tools do, and the session's answer must say
/// the same thing the daemon does.
pub fn placement_here(workspace: &Path) -> Option<Placement> {
    let d = resolve(workspace).ok()?;
    is_up(&d.socket).then_some(d.placement)?
}

/// The store to hand the daemon: the data directory, or its `sessions.db` while the directory has
/// not been split yet. The daemon refuses an unsplit directory but still opens the old file.
pub(crate) fn store_in(dir: &Path) -> PathBuf {
    let old = dir.join("sessions.db");
    if old.is_file() && !dir.join("shared.db").exists() {
        old
    } else {
        dir.to_path_buf()
    }
}

/// Is something accepting connections on this socket right now? A connect, not a `stat`: the
/// daemon's own shutdown unlinks the socket file while the process goes on listening on the
/// nameless inode, so "is there a file" answers *no* for a folder that has a daemon.
pub fn is_up(socket: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket).is_ok()
}

/// The daemon's binary: `$LETIBOT_BIN`, then beside this executable, then `harnessd` on `PATH`.
/// The one beside the bridge is its own build, so it speaks the same store layout; an older
/// install earlier on `PATH` would be handed flags it does not know.
fn daemon_binary() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("LETIBOT_BIN")
        && !dir.is_empty()
    {
        let p = PathBuf::from(dir).join("harnessd");
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!(
                "$LETIBOT_BIN is set but there is no harnessd at {}",
                p.display()
            ))
        };
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join("harnessd");
        if p.is_file() {
            return Ok(p);
        }
    }
    if let Some(path) = std::env::var_os("PATH")
        && let Some(found) = std::env::split_paths(&path)
            .map(|d| d.join("harnessd"))
            .find(|p| p.is_file())
    {
        return Ok(found);
    }
    Err("no harnessd: set $LETIBOT_BIN to the directory holding it, or put it on PATH".into())
}

/// [`daemon_args_for`] for a bridge's package: the daemon's first session is this process's
/// seat's child. The flag tests' door; a start goes through `ensure_here_with`.
#[cfg(test)]
fn daemon_args(
    d: &Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
) -> Vec<String> {
    daemon_args_for(
        d,
        model,
        mode,
        placement,
        session,
        Some(&crate::rooms::seat()),
    )
}

/// The daemon's flags, as the `leticode` wrapper passes them: a seat, an approval point and a
/// shell, `--no-queue` because a package worker is not the queue holder, and `--parent-seat` for
/// `parent_seat` - a bridge's package. `None` starts the daemon as a person's own session: a root.
fn daemon_args_for(
    d: &Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
    parent_seat: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--workspace".into(),
        d.workspace.display().to_string(),
        "--store".into(),
        d.store.display().to_string(),
        "--socket".into(),
        d.socket.display().to_string(),
        "--role".into(),
        "leticode".into(),
        // The gate's asks go to an attached head, which is this bridge. `console` reads
        // the daemon's own stdin, and a detached daemon has none - every gated call would
        // refuse with "nobody answered".
        "--adjudicator".into(),
        "head".into(),
        "--mode".into(),
        mode.into(),
        "--bash".into(),
        // See this function's doc: a package's daemon serves no queue.
        "--no-queue".into(),
    ];
    // A package is this seat's child, not a top-level service. The value is the SEAT'S ID and
    // not the label it is drawn by: a session that seat started joins its starter's SUBTREE
    // room, and the id is the one identity both halves of a start agree on - `lab2x1/cc-<conv>`
    // here, and `cc-<conv>` as the parent edge of a session created later in a running daemon.
    if let Some(seat) = parent_seat.filter(|s| !s.trim().is_empty()) {
        args.push("--parent-seat".into());
        args.push(seat.into());
    }
    // The id the daemon's own first session must have. A package's owner row, its worktree and the
    // branch `pk/<sid8>/<name>` are all named by it, and all three exist before the session does, so
    // the daemon is told which id to open rather than minting one of its own.
    if let Some(id) = session.filter(|s| !s.trim().is_empty()) {
        args.push("--session".into());
        args.push(id.into());
    }
    if let Some(host) = placement.host() {
        args.push("--host".into());
        args.push(host.into());
    }
    // A VM ON that machine, which is the pair `--host NAME --where firecode` and not another
    // placement: the host's own `firecode` boots the guest over this daemon's ssh link. Spelled
    // the way harnessd parses it - `--vm` is the launcher's alias, expanded before it gets here.
    if placement.is_vm() {
        args.push("--where".into());
        args.push("firecode".into());
    }
    // Claude Code and Codex are engines the session's `/models` moves to, never the metered
    // `--provider` the resolver reads their words as: the daemon's own default stands until then.
    let engine = model.is_some_and(|m| {
        letibot_harnessd::claude_engine::Choice::parse(m.trim()).is_some()
            || letibot_harnessd::codex_engine::Choice::parse(m.trim()).is_some()
    });
    if let Some(m) = model.filter(|m| !m.trim().is_empty() && !engine) {
        // The tree's one rule for what a name means. A bare door is `--provider NAME` and the
        // daemon resolves its default model, so the two cannot disagree about `deepseek`;
        // `deepseek/MODEL` names both; anything else is the local binding `--model` means.
        match letibot_harnessd::slash::model_named(m, None) {
            letibot_harnessd::slash::Named::Door { name, model, .. } if m.contains('/') => {
                args.push("--provider".into());
                args.push(name.into());
                args.push("--model".into());
                args.push(model);
            }
            letibot_harnessd::slash::Named::Door { name, .. } => {
                args.push("--provider".into());
                args.push(name.into());
            }
            letibot_harnessd::slash::Named::Unknown { provider, model } => {
                args.push("--provider".into());
                args.push(provider);
                if let Some(model) = model {
                    args.push("--model".into());
                    args.push(model);
                }
            }
            letibot_harnessd::slash::Named::Local { alias, .. } => {
                args.push("--model".into());
                args.push(alias);
            }
            // Refused by `leticode_start` before a daemon is ever started; said as the local
            // binding it has always been, rather than this bridge picking one of the addresses.
            letibot_harnessd::slash::Named::Ambiguous { model, .. } => {
                args.push("--model".into());
                args.push(model);
            }
        }
    }
    args
}

/// A package daemon's wall-clock bound in seconds: the reaper's hard TTL plus an hour. The user
/// manager enforces it, so it holds with every letibot process wedged (`docs/lifecycle.md` d.7).
pub const RUNTIME_BOUND_SECS: u64 =
    (letibot_tools::lifecycle::PACKAGE_HARD_TTL_MS / 1000) as u64 + 3600;

/// How long the probe for a bounded scope may take: a user manager that does not answer must not
/// hold a package's start.
const SCOPE_PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// `systemd-run` on `PATH`, on Linux only.
fn systemd_run() -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("systemd-run"))
        .find(|p| p.is_file())
}

/// Will this `systemd-run` make a user scope carrying the runtime bound? Asked once per binary
/// and bounded. A manager that refuses the property leaves the package unbounded, as before.
fn scope_takes_bound(run: &Path) -> bool {
    static ASKED: std::sync::Mutex<Vec<(PathBuf, bool)>> = std::sync::Mutex::new(Vec::new());
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, ok)) = asked.iter().find(|(p, _)| p == run) {
        return *ok;
    }
    let ok = probe_scope(run);
    asked.push((run.to_path_buf(), ok));
    ok
}

fn probe_scope(run: &Path) -> bool {
    let Ok(mut child) = Command::new(run)
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--expand-environment=no",
            "-p",
        ])
        .arg(format!("RuntimeMaxSec={RUNTIME_BOUND_SECS}"))
        .args(["--", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let by = std::time::Instant::now() + SCOPE_PROBE_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < by => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Is the owner this daemon is opened for a standing one? Its row is written before this daemon is
/// spawned - a package's by `package_worktree`, a reopened one's by the daemon that first held it -
/// and the wall-clock bound below is the reaper's hard TTL's backstop, so the exemption is the same
/// row's fact rather than an argument carried down to say it a second time.
fn standing_owner(d: &Daemon, session: Option<&str>) -> bool {
    let Some(id) = session else {
        return false;
    };
    crate::store::open_read(&d.store, "owner", None)
        .ok()
        .and_then(|s| s.owner(id).ok().flatten())
        .is_some_and(|o| o.standing)
}

/// The words that start a package daemon in its own scope under `letibot.slice`, with the
/// runtime bound, ending at `--` so the daemon's own command follows.
fn scope_args(d: &Daemon, session: Option<&str>) -> Vec<String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_nanos())
        .unwrap_or(0);
    let mut words: Vec<String> = [
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "--expand-environment=no",
    ]
    .map(String::from)
    .to_vec();
    words.push("--unit".into());
    words.push(format!("letibot-package-{}-{nanos}", d.key));
    for w in [
        "--slice",
        "letibot.slice",
        "-p",
        "Delegate=yes",
        "-p",
        "OOMPolicy=continue",
        "-p",
    ] {
        words.push(w.into());
    }
    // A standing owner is exempt from the hard TTL, and this bound IS that TTL's backstop: the user
    // manager ending a monitor package's daemon an hour later is the same silent death, a day in.
    if !standing_owner(d, session) {
        words.push(format!("RuntimeMaxSec={RUNTIME_BOUND_SECS}"));
    }
    words.push("--".into());
    words
}

/// Start the daemon detached, in its own session, writing to its own log, and hand back the
/// child. `setsid` rather than a plain spawn: a daemon that died with the MCP process would take
/// every session it holds with it, which is what the two-process split exists to deny.
fn start(
    binary: &Path,
    d: &Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
    parent_seat: Option<&str>,
) -> Result<std::process::Child, String> {
    let scope = systemd_run().filter(|run| scope_takes_bound(run));
    start_with(
        scope.as_deref(),
        binary,
        d,
        model,
        mode,
        placement,
        session,
        parent_seat,
    )
}

/// [`start`], in the bounded scope `systemd_run` makes when there is one. A scope runs the
/// command in place, so the child's pid is the daemon's.
#[allow(clippy::too_many_arguments)]
fn start_with(
    systemd_run: Option<&Path>,
    binary: &Path,
    d: &Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
    parent_seat: Option<&str>,
) -> Result<std::process::Child, String> {
    if let Some(dir) = d.log.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if let Some(dir) = d.socket.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&d.log)
        .map_err(|e| format!("{}: {e}", d.log.display()))?;
    let log2 = log
        .try_clone()
        .map_err(|e| format!("{}: {e}", d.log.display()))?;
    let mut cmd = match systemd_run {
        Some(run) => {
            let mut c = Command::new(run);
            c.args(scope_args(d, session)).arg(binary);
            c
        }
        None => Command::new(binary),
    };
    cmd.args(daemon_args_for(
        d,
        model,
        mode,
        placement,
        session,
        parent_seat,
    ))
    // The daemon links libllama for its TOKENIZER, and ggml registers every backend at
    // load - 1.1 GB of a card for ops it never runs. `scripts/letibot` blindfolds it
    // with the same variable, for the same reason and for harnessd only.
    .env("CUDA_VISIBLE_DEVICES", "")
    .stdin(Stdio::null())
    .stdout(Stdio::from(log))
    .stderr(Stdio::from(log2));
    // SAFETY: `setsid` is async-signal-safe and touches nothing the child's own state
    // needs; it runs between fork and exec, which is what `pre_exec` is for.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| format!("starting {}: {e}", binary.display()))
}

/// Every child this process starts is waited for - the tree's rule: *any process letibot
/// starts is supervised*. A `Child` is not waited for on drop, so a bridge that dropped it at
/// the pid left every exited daemon `<defunct>`. Waiting is not owning: the child is `setsid`'d.
fn reap(mut child: std::process::Child) -> Ended {
    let pid = child.id();
    let ended = Ended::default();
    let slot = ended.clone();
    let at = std::time::Instant::now();
    let spawned = std::thread::Builder::new()
        .name(format!("reap-{pid}"))
        .spawn(move || {
            // That it ended ends the start wait; what `wait` said is what a refusal quotes.
            let status = child.wait().ok();
            slot.set(status, at.elapsed());
        });
    if let Err(e) = spawned {
        // Said rather than silent, and the daemon is not harmed by it: the only thing lost
        // is this process's tidiness, which is exactly the defect this function exists for - so
        // a bridge that cannot afford a thread says so on its stderr instead of leaking quietly.
        eprintln!(
            "  harnessd pid {pid} will not be waited for: the reaping thread could not be \
             started ({e}). It becomes a zombie of this process when it exits; the daemon itself \
             is unaffected and outlives this bridge."
        );
    }
    ended
}

/// This folder's daemon started, detached, and reaped when it exits - the pid the answer
/// names and nothing else about the child. The binary is the caller's so that the start path a
/// test drives is the one a daemon start really takes; resolving it is `ensure`'s business.
#[allow(clippy::too_many_arguments)]
fn spawn(
    binary: &Path,
    d: &Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
    parent_seat: Option<&str>,
) -> Result<(u32, Ended), String> {
    let child = start(binary, d, model, mode, placement, session, parent_seat)?;
    let pid = child.id();
    let ended = reap(child);
    Ok((pid, ended))
}

/// How a daemon this process started ended, once its reaper has its status. One shared slot per
/// daemon: the reaper fills it and a refusal reads it.
#[derive(Clone, Default)]
struct Ended(Arc<EndedSlot>);

#[derive(Default)]
struct EndedSlot {
    how: Mutex<Option<How>>,
    told: Condvar,
}

/// What `wait` said, and how long the daemon ran first. `status` is `None` when `wait` itself
/// failed, which has nobody to tell but the refusal that reads this.
#[derive(Clone, Copy)]
struct How {
    status: Option<ExitStatus>,
    ran_for: std::time::Duration,
}

impl Ended {
    /// Set once a started daemon has exited and been reaped.
    fn yes(&self) -> bool {
        self.0
            .how
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn set(&self, status: Option<ExitStatus>, ran_for: std::time::Duration) {
        *self.0.how.lock().unwrap_or_else(|e| e.into_inner()) = Some(How { status, ran_for });
        self.0.told.notify_all();
    }

    /// The status once the reaper has it, waiting up to `patience` otherwise: the EOF a head
    /// reads can come moments before the reaper's `wait` returns.
    fn how_within(&self, patience: std::time::Duration) -> Option<How> {
        let how = self.0.how.lock().unwrap_or_else(|e| e.into_inner());
        let (how, _) = self
            .0
            .told
            .wait_timeout_while(how, patience, |how| how.is_none())
            .unwrap_or_else(|e| e.into_inner());
        *how
    }
}

/// The file a daemon started FOR a session writes its output to: that session's own log
/// directory, beside its start record, so a crash before any logging is set up lands there.
const OUTPUT: &str = "daemon.log";

/// How long a refusal waits for the status of a daemon whose socket has just closed.
const END_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// How many of the record's last lines a refusal quotes.
const RECORD_LINES: usize = 12;

/// A daemon this process started, beyond what its [`Daemon`] carries: where its output went,
/// where it keeps its start record, and how it ended.
#[derive(Clone)]
struct Started {
    pid: u32,
    log: PathBuf,
    record: Option<PathBuf>,
    ended: Ended,
}

/// Every daemon this process started, by the socket it was started for. One folder has one
/// socket. Nothing is evicted: a row outlives the daemon it describes, and is what a later call
/// reads when that daemon is gone.
static STARTED: Mutex<Vec<(PathBuf, Started)>> = Mutex::new(Vec::new());

/// Write down the daemon this call started, so a later call can say how it ended.
fn note_started(d: &Daemon, pid: u32, record: Option<PathBuf>, ended: &Ended) {
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    started.retain(|(socket, _)| socket != &d.socket);
    started.push((
        d.socket.clone(),
        Started {
            pid,
            log: d.log.clone(),
            record,
            ended: ended.clone(),
        },
    ));
}

/// A daemon this process started, and how it ended: for a refusal that would otherwise say only
/// that the daemon went away.
#[derive(Debug, Clone)]
pub struct End {
    /// The pid the start's answer would have named.
    pub pid: u32,
    /// What `wait` said; `None` when `wait` itself could not.
    pub status: Option<ExitStatus>,
    /// How long the daemon ran.
    pub ran_for: std::time::Duration,
    /// Where its output went: the file its stdout and stderr were tied to.
    pub log: PathBuf,
    /// Its own start record, where it keeps one: a daemon started for a session
    /// ([`letibot_paths::START_RECORD`]).
    pub record: Option<PathBuf>,
}

impl End {
    /// `with exit status 3`, `killed by signal 9 (SIGKILL)`: what `wait` said, in words.
    pub fn in_words(&self) -> String {
        use std::os::unix::process::ExitStatusExt;
        match self.status {
            Some(status) => match (status.code(), status.signal()) {
                (Some(code), _) => format!("with exit status {code}"),
                (None, Some(signal)) => {
                    format!("killed by signal {signal} ({})", signal_name(signal))
                }
                (None, None) => "in a way `wait` did not name".to_string(),
            },
            None => "and `wait` could not say how".to_string(),
        }
    }

    /// How long it ran: `0.0s`, `6.4s`, `2m 3s`, `1h 2m`.
    pub fn ran(&self) -> String {
        let secs = self.ran_for.as_secs_f64();
        if secs < 60.0 {
            return format!("{secs:.1}s");
        }
        let secs = self.ran_for.as_secs();
        let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
        if h > 0 {
            format!("{h}h {m}m")
        } else {
            format!("{m}m {s}s")
        }
    }

    /// The whole of it, for a refusal: the status, how long it ran, where its output went and the
    /// last lines of its record.
    pub fn said(&self) -> String {
        let mut said = format!(
            "The daemon (pid {}) ended {} after it started: {}. Its output is {}.",
            self.pid,
            self.ran(),
            self.in_words(),
            self.log.display()
        );
        if let Some(record) = &self.record {
            said.push_str(&format!(
                "\nIts start record is {}, and its last lines are:\n{}",
                record.display(),
                tail(record, RECORD_LINES)
            ));
        }
        said
    }
}

/// The names of the signals a daemon is killed by on every platform this builds for; a number
/// the table does not know is said as a number.
fn signal_name(signal: i32) -> &'static str {
    match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        _ => "a signal",
    }
}

/// The end of the daemon this process started for `socket` ([`End`]), or `None` while it runs
/// and for a daemon this process never started. A daemon that has just died is given
/// [`END_PATIENCE`] for its reaper to be heard.
pub fn end_of(socket: &Path) -> Option<End> {
    let started = {
        let table = STARTED.lock().unwrap_or_else(|e| e.into_inner());
        table
            .iter()
            .find(|(at, _)| at == socket)
            .map(|(_, started)| started.clone())?
    };
    let how = started.ended.how_within(END_PATIENCE)?;
    Some(End {
        pid: started.pid,
        status: how.status,
        ran_for: how.ran_for,
        log: started.log,
        record: started.record,
    })
}

/// `why`, and under it how the daemon this process started for `socket` ended, when it has:
/// "went away" on its own names neither the status nor the record.
pub fn saying_how_it_ended(socket: &Path, why: String) -> String {
    match end_of(socket) {
        Some(end) => format!("{why}\n{}", end.said()),
        None => why,
    }
}

/// How long a started daemon that is still running gets to bind its socket. Long, because on a
/// loaded box its store opens queue behind other daemons' writes; an exited daemon fails at once.
pub const START_PATIENCE: std::time::Duration = std::time::Duration::from_secs(300);

/// What the start wait saw: the socket, the daemon gone, or the patience spent.
#[derive(Debug, PartialEq, Eq)]
enum Came {
    Up,
    Exited,
    TimedOut,
}

/// Poll `up` until it answers, the daemon exits, or `patience` runs out.
fn wait_up(
    up: impl Fn() -> bool,
    ended: &Ended,
    patience: std::time::Duration,
    step: std::time::Duration,
) -> Came {
    let deadline = std::time::Instant::now() + patience;
    loop {
        if up() {
            return Came::Up;
        }
        // Read after `up`, so a daemon that bound and then exited is not called gone.
        if ended.yes() {
            return if up() { Came::Up } else { Came::Exited };
        }
        if std::time::Instant::now() >= deadline {
            return Came::TimedOut;
        }
        std::thread::sleep(step);
    }
}

/// The launcher that starts a coordinator: `$LETIBOT_ROOM_SUPERVISOR`, else `letibot` on `PATH`.
fn room_launcher() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LETIBOT_ROOM_SUPERVISOR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p)).filter(|p| p.is_file());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("letibot"))
        .find(|c| c.is_file())
}

/// Make sure the host coordinator is serving before a daemon opens its sessions, which join the
/// rooms at open. `letibot --room` is the launcher's idempotent verb. A failure is a sentence,
/// never fatal.
pub fn ensure_room(launcher: &Path) -> Result<(), String> {
    let ended = letibot_tools::rpc::run_bounded(
        launcher,
        &["--room".to_string()],
        std::time::Duration::from_secs(60),
    );
    match ended {
        letibot_tools::rpc::Ended::Answered(out) if out.status.success() => Ok(()),
        letibot_tools::rpc::Ended::Answered(out) => Err(format!(
            "`{} --room` answered {}",
            launcher.display(),
            out.status
        )),
        letibot_tools::rpc::Ended::TimedOut => Err(format!(
            "`{} --room` did not finish within 60s",
            launcher.display()
        )),
        letibot_tools::rpc::Ended::Unstartable(why) => Err(format!(
            "`{} --room` could not run: {why}",
            launcher.display()
        )),
    }
}

/// [`ensure_room`] for this host, said once on stderr when it cannot. The daemon still starts: a
/// session with no room works, and its `room` tool refuses by name.
fn ensure_host_room() {
    let Some(launcher) = room_launcher() else {
        return;
    };
    if let Err(why) = ensure_room(&launcher) {
        eprintln!("  the host room did not start ({why}); sessions will not be in any room");
    }
}

/// This folder's daemon, started if nothing is listening, and never one whose placement is
/// not the one asked for. A daemon already up with another placement is refused, not reused
/// and not stopped: stopping it would end sessions somebody else is running.
pub fn ensure(
    worktree: &Path,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
) -> Result<Daemon, String> {
    ensure_with(worktree, model, mode, placement, None)
}

/// [`ensure`], with the id the daemon's own first session must carry: a package's owner row and the
/// worktree and branch it names exist before the session does, so the id is
/// the caller's to name and the daemon opens the session it is told to.
pub fn ensure_with(
    worktree: &Path,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
) -> Result<Daemon, String> {
    let d = resolve(worktree)?;
    // Not in `ensure_here`: that is the shape a test drives with a stub binary, and it must not
    // start a real coordinator.
    if !is_up(&d.socket) {
        ensure_host_room();
    }
    ensure_here_with(d, model, mode, placement, session)
}

/// [`ensure_with`], saying whose child the daemon's first session is: `parent_seat` is a
/// bridge's package, and `None` starts the daemon as the launcher starts a person's own session.
#[allow(clippy::too_many_arguments)]
pub fn ensure_as(
    worktree: &Path,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
    parent_seat: Option<&str>,
) -> Result<Daemon, String> {
    let d = resolve(worktree)?;
    // Not in `ensure_here`: that is the shape a test drives with a stub binary, and it must not
    // start a real coordinator.
    if !is_up(&d.socket) {
        ensure_host_room();
    }
    ensure_here_for(d, model, mode, placement, session, parent_seat)
}

/// [`ensure`] for a daemon already resolved - the shape a test drives, with a socket it bound
/// itself and no folder to hash.
pub fn ensure_here(
    d: Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
) -> Result<Daemon, String> {
    ensure_here_with(d, model, mode, placement, None)
}

/// [`ensure_here`] with the id the daemon's first session must carry - see [`ensure_with`] - for
/// a bridge's package: the daemon's first session is this process's seat's child.
pub fn ensure_here_with(
    d: Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
) -> Result<Daemon, String> {
    ensure_here_for(
        d,
        model,
        mode,
        placement,
        session,
        Some(&crate::rooms::seat()),
    )
}

/// [`ensure_here_with`], saying whose child the daemon's first session is - see [`ensure_as`].
#[allow(clippy::too_many_arguments)]
fn ensure_here_for(
    mut d: Daemon,
    model: Option<&str>,
    mode: &str,
    placement: &Placement,
    session: Option<&str>,
    parent_seat: Option<&str>,
) -> Result<Daemon, String> {
    if is_up(&d.socket) {
        if d.placement.as_ref() != Some(placement) {
            return Err(placed_elsewhere(&d, placement));
        }
        // Up, and placed where this call asked. One more fact decides whether this call joins it:
        // which BUILD it is running. See [`retire_for_build`].
        if !retire_for_build(&d) {
            return Ok(d);
        }
        // It held nothing, it stopped, and its socket went with it. What follows is the start,
        // which is the installed build.
    }
    // A second daemon for one folder is what corrupts a transcript, and the refusal that
    // catches it is harnessd's own folder claim. So the start is attempted, and a refusal
    // reaches the caller as the log tail rather than being pre-empted by a guess.
    //
    // A daemon started for a session writes its output into that session's own log directory,
    // beside its start record, and a refusal quotes both.
    let record = session
        .filter(|s| !s.trim().is_empty())
        .map(|s| for_a_session(&mut d, s))
        .unwrap_or_default();
    let (pid, ended) = spawn(
        &daemon_binary()?,
        &d,
        model,
        mode,
        placement,
        session,
        parent_seat,
    )?;
    note_started(&d, pid, record.clone(), &ended);
    let came = wait_up(
        || is_up(&d.socket),
        &ended,
        START_PATIENCE,
        std::time::Duration::from_millis(500),
    );
    if came == Came::Up && serving_pid(&d.socket).is_some_and(|p| p != pid) {
        // Two starts raced past `is_up`: this call's daemon lost the folder claim and the
        // socket is the winner's, so what ends on it later is not this call's to explain.
        forget_started(&d.socket);
        return join_winner(d, placement);
    }
    if came == Came::Up {
        d.started = true;
        // The record the launcher's own verbs read: `--ls`,
        // `--stop N` and the attach banner all read `<key>.json` beside the socket, so a
        // daemon started here must leave one. A record that cannot be written is said.
        if let Err(e) = write_record(&d, pid, model) {
            eprintln!(
                "  harnessd pid {pid} came up and its record could not be written: {e}. \
                 `letibot --ls` will not list it until a launcher starts this folder's \
                 daemon itself."
            );
        }
        // The daemon's own record, read back rather than echoed: what it wrote is what a
        // later head will read. The flags this call passed are the fallback for a daemon
        // whose build predates the record.
        d.placement = letibot_sessionlog::placement::read(&d.socket)
            .and_then(|s| Placement::parse(&s).ok())
            .or_else(|| Some(placement.clone()));
        return Ok(d);
    }
    let how = match came {
        Came::Exited => "it exited before anything was accepting on".to_string(),
        _ => format!(
            "it is still running, and nothing was accepting within {}s on",
            START_PATIENCE.as_secs()
        ),
    };
    // How it ended, when it ended; a daemon still starting has neither yet.
    let end = (came == Came::Exited).then(|| end_of(&d.socket)).flatten();
    let ended = end
        .as_ref()
        .map(|end| format!(" — {}, {} after it started", end.in_words(), end.ran()))
        .unwrap_or_default();
    let mut said = format!(
        "the daemon for {} (pid {pid}) did not come up: {how}{}{ended}.\n\
         Its log is {} and its last lines are:\n{}",
        d.workspace.display(),
        d.socket.display(),
        d.log.display(),
        tail(&d.log, 15)
    );
    if let Some(end) = &end
        && let Some(record) = &end.record
    {
        said.push_str(&format!(
            "\nIts start record is {}, and its last lines are:\n{}",
            record.display(),
            tail(record, RECORD_LINES)
        ));
    }
    Err(said)
}

/// A daemon started for `session`: its output goes to [`OUTPUT`] in the session's own log
/// directory unless `$LETIBOT_LOG` names one, and its start record is the one the daemon keeps
/// there either way.
fn for_a_session(d: &mut Daemon, session: &str) -> Option<PathBuf> {
    if std::env::var_os("LETIBOT_LOG").is_none_or(|v| v.is_empty())
        && let Some(dir) = letibot_paths::session_logs_dir(session)
    {
        d.log = dir.join(OUTPUT);
    }
    letibot_paths::start_record_at(session)
}

/// The daemon started for `socket` is not this process's to describe any more: another
/// daemon serves that socket (`ensure_here_with`, when two starts raced).
fn forget_started(socket: &Path) {
    STARTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(at, _)| at != socket);
}

/// The pid serving `socket`, from the kernel at connect. `None` when it will not say.
fn serving_pid(socket: &Path) -> Option<u32> {
    let s = std::os::unix::net::UnixStream::connect(socket).ok()?;
    letibot_sessionlog::peer::peer_pid(&s).map(|p| p as u32)
}

/// Another start's daemon, joined as one already up. Its placement record is written just
/// after its bind, so it gets a short wait; still none is refused, as for any unplaced daemon.
fn join_winner(mut d: Daemon, placement: &Placement) -> Result<Daemon, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        d.placement =
            letibot_sessionlog::placement::read(&d.socket).and_then(|s| Placement::parse(&s).ok());
        if d.placement.is_some() || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if d.placement.as_ref() == Some(placement) {
        return Ok(d);
    }
    Err(placed_elsewhere(&d, placement))
}

/// How long a daemon asked to stop for a rebuild is given before this call gives up and joins it.
/// Its own shutdown is an unlink-and-return, so this is patience for a stuck worker, not for boot.
const BUILD_RESTART_PATIENCE: std::time::Duration = std::time::Duration::from_secs(15);

/// The build the daemon beside this socket says it is, against the build this call would start.
/// `Some((running, installed))` when both are known and they differ.
///
/// `None` means the two are the same or one side is unknown: a daemon from a build that predates
/// the record's `build` line, a socket whose record belongs to a daemon that is gone, or a binary
/// that carries no stamp. An unknown is `None` on purpose - a caller that stopped a daemon over it
/// would end a session to fix nothing.
fn build_skew(socket: &Path) -> Option<(String, String)> {
    let running = letibot_sessionlog::placement::build(socket)?;
    let installed = crate::exe_stamp::stamp_of_path(&daemon_binary().ok()?)?;
    (running != installed).then_some((running, installed))
}

/// The pair of builds this process last declined to restart a daemon for, with the socket it
/// declined on. Set by [`retire_for_build`] when it joined an older build anyway or could not stop
/// it, cleared when a daemon did leave.
static JOINED_SKEWED: std::sync::Mutex<Option<(std::path::PathBuf, String, String)>> =
    std::sync::Mutex::new(None);

/// [`retire_for_build`] for the path that runs on every verb that names a session: once this
/// process has asked a daemon what it holds and joined its older build anyway, the same question is
/// not asked again for the same two builds. Asking is a control attach whose `Hello` carries every
/// session the daemon holds, which is a round trip bought per call for an answer that has not
/// changed. An explicit start does not use this: `leticode_start` asks every time, because the
/// session that held the old daemon open may have ended since.
pub(crate) fn retire_for_build_once(d: &Daemon) -> bool {
    let Some((running, installed)) = build_skew(&d.socket) else {
        return false;
    };
    {
        let declined = JOINED_SKEWED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if declined.as_ref().is_some_and(|(skipped, was, now)| {
            *skipped == d.socket && *was == running && *now == installed
        }) {
            return false;
        }
    }
    retire_for_build(d)
}

/// A daemon that is up is the build it started with, and the socket says nothing about which one
/// that was. When the record beside it names another build than the one this call would start, and
/// the daemon holds no live session, this call stops it so the start below is the installed build:
/// `leticode_stop` then `leticode_start` is how a package is moved onto a new build, and until now
/// the start reattached to the old process instead (`daemon_started: false`).
///
/// `true` is "it left - start your own". Every other answer is `false` and the caller joins as it
/// did before: the stamps match, one is unknown, the daemon holds a session, it will not say what
/// it holds, or it would not stop. A build one commit behind is worth less than a session ended,
/// which is the same rule [`placed_elsewhere`] applies to a daemon placed somewhere else.
pub(crate) fn retire_for_build(d: &Daemon) -> bool {
    let Some((running, installed)) = build_skew(&d.socket) else {
        return false;
    };
    if crate::head::daemon_holds_a_session(d) != Some(false) {
        eprintln!(
            "  the daemon for {} is build {running} and the installed build is {installed}, but it \
             holds a session or would not say what it holds: joining it rather than stopping it.",
            d.workspace.display()
        );
        remember_skew(d, &running, &installed);
        return false;
    }
    if !crate::head::stop_daemon(d, "leticode", BUILD_RESTART_PATIENCE) {
        eprintln!(
            "  the daemon for {} (build {running}) did not stop within {}s of being asked: joining \
             it on the older build.",
            d.workspace.display(),
            BUILD_RESTART_PATIENCE.as_secs()
        );
        // Recorded as joined: asking again would send another Stop to a daemon that is not
        // answering, on every verb, until something else ends it.
        remember_skew(d, &running, &installed);
        return false;
    }
    eprintln!(
        "  the daemon for {} held nothing and ran build {running}; it is stopped so this start is \
         build {installed}.",
        d.workspace.display()
    );
    // Whatever this socket's daemon answered, it is gone. A daemon started later on the older
    // build is a different question and gets asked again.
    forget_skew();
    true
}

fn remember_skew(d: &Daemon, running: &str, installed: &str) {
    let mut slot = JOINED_SKEWED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Some((d.socket.clone(), running.to_owned(), installed.to_owned()));
}

fn forget_skew() {
    let mut slot = JOINED_SKEWED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = None;
}

/// The refusal for a daemon that is already up and placed somewhere else. It says three
/// things, because a refusal a caller cannot act on costs an hour: where the running daemon's
/// tools run, that this bridge will not change it, and the one command that ends it.
pub(crate) fn placed_elsewhere(d: &Daemon, asked: &Placement) -> String {
    let running = match d.placement.as_ref().and_then(Placement::host) {
        Some(host) => format!("its tools run on `{host}`"),
        None => match d.placement {
            Some(_) => "its tools run on this box".to_string(),
            None => format!(
                "it recorded no placement beside its socket ({}), so this bridge cannot tell \
                 whether its tools run here or on a host — a daemon from a build before the \
                 record existed, or one whose record belongs to a socket that is gone",
                letibot_sessionlog::placement::path(&d.socket).display()
            ),
        },
    };
    crate::known_issue::append(
        "placed_elsewhere",
        format!(
            "a daemon is already up for {} ({}) and {running}, but this call asked for `{}`. \
             Nothing was started and nothing was joined: a package that joined it would run its \
             tools somewhere other than it was told, and no answer would say so. Stop it — \
             `letibot --stop {}` (or `letibot --stop` in that folder) — and call again; the next \
             start is this call's own and carries the placement it asked for",
            d.workspace.display(),
            d.socket.display(),
            asked.as_str(),
            d.workspace.display()
        ),
    )
}

/// The last `n` lines of a file, or the reason it could not be read.
fn tail(path: &Path, n: usize) -> String {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let lines: Vec<&str> = text.lines().rev().take(n).collect();
            lines.into_iter().rev().collect::<Vec<&str>>().join("\n")
        }
        Err(e) => format!("(could not read {}: {e})", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon still starting is waited for past the old fixed 30 s; a slow store at boot held
    /// one for 40 s and the bridge gave up on a daemon that came up moments later.
    #[test]
    fn a_daemon_still_running_is_waited_for_past_thirty_seconds() {
        assert!(START_PATIENCE >= std::time::Duration::from_secs(120));
        let polls = std::sync::atomic::AtomicU32::new(0);
        let came = wait_up(
            || polls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 80,
            &Ended::default(),
            START_PATIENCE,
            std::time::Duration::ZERO,
        );
        assert_eq!(
            came,
            Came::Up,
            "60 polls was the old limit; this one bound on the 81st"
        );
    }

    /// A daemon that exited is not waited for at all: the caller gets the log tail now.
    #[test]
    fn an_exited_daemon_fails_the_wait_at_once() {
        let ended = Ended::default();
        ended.set(None, std::time::Duration::ZERO);
        let t = std::time::Instant::now();
        let came = wait_up(
            || false,
            &ended,
            START_PATIENCE,
            std::time::Duration::from_millis(500),
        );
        assert_eq!(came, Came::Exited);
        assert!(
            t.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(
            wait_up(
                || false,
                &Ended::default(),
                std::time::Duration::ZERO,
                std::time::Duration::ZERO
            ),
            Came::TimedOut,
            "and a running daemon still has a ceiling"
        );
    }

    /// A daemon that ended is said with what `wait` saw and with the last lines of its record.
    #[test]
    fn a_daemon_that_ended_is_said_with_its_status_and_its_record() {
        let dir =
            letibot_sessionlog::testing::scratch(&format!("letibot-ended-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let record = dir.join(letibot_paths::START_RECORD);
        // What a real daemon writes to its record before it dies, and then its end: it never binds.
        letibot_tools::testing::write_stub(
            &dir.join("harnessd"),
            &format!(
                "#!/bin/sh\n[ $# -eq 0 ] && exit 0\n\
                 {{ echo \"start: pid $$, session s-ended, argv: harnessd\"; \
                    echo \"step: binding the socket\"; }} > {record}\n\
                 exit 7\n",
                record = record.display()
            ),
        );
        let d = Daemon {
            workspace: dir.clone(),
            key: "ended0000000".into(),
            socket: dir.join("daemon.sock"),
            log: dir.join("daemon.log"),
            store: dir.join("sessions.db"),
            placement: None,
            started: false,
        };
        let (pid, ended) = spawn(
            &dir.join("harnessd"),
            &d,
            None,
            "writes-allowed",
            &Placement::Host,
            None,
            None,
        )
        .expect("the stub starts");
        note_started(&d, pid, Some(record.clone()), &ended);

        let why = "the daemon closed this connection: the daemon went away without saying goodbye"
            .to_string();
        let said = saying_how_it_ended(&d.socket, why.clone());
        assert!(
            said.starts_with(&format!("{why}\nThe daemon (pid {pid}) ended ")),
            "the refusal, and under it the end:\n{said}"
        );
        assert!(
            said.contains("after it started: with exit status 7. Its output is "),
            "{said}"
        );
        assert!(
            said.contains("start: pid ") && said.contains("step: binding the socket"),
            "the record's last lines:\n{said}"
        );
        assert!(said.contains(&record.display().to_string()), "{said}");

        // A socket this process started no daemon for is nobody's end, and a row taken off the
        // book (another daemon serves that socket now) is not one either: `why` as it was.
        assert_eq!(
            saying_how_it_ended(&dir.join("other.sock"), why.clone()),
            why
        );
        forget_started(&d.socket);
        assert_eq!(saying_how_it_ended(&d.socket, why.clone()), why);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What `wait` said, in words: a status is a status, a signal names itself, and nothing from
    /// `wait` is said as nothing.
    #[test]
    fn a_status_is_said_in_words_and_a_signal_names_itself() {
        use std::os::unix::process::ExitStatusExt;
        let end = |raw: i32| End {
            pid: 1,
            status: Some(ExitStatus::from_raw(raw)),
            ran_for: std::time::Duration::from_millis(6_400),
            log: PathBuf::from("/l"),
            record: None,
        };
        assert_eq!(end(7 << 8).in_words(), "with exit status 7");
        assert_eq!(end(0).in_words(), "with exit status 0");
        assert_eq!(
            end(libc::SIGKILL).in_words(),
            "killed by signal 9 (SIGKILL)"
        );
        assert_eq!(
            end(libc::SIGSEGV).in_words(),
            "killed by signal 11 (SIGSEGV)"
        );
        assert_eq!(end(libc::SIGKILL).ran(), "6.4s");
        assert_eq!(
            End {
                ran_for: std::time::Duration::from_secs(123),
                ..end(0)
            }
            .ran(),
            "2m 3s"
        );
        assert_eq!(
            End {
                ran_for: std::time::Duration::from_secs(3720),
                ..end(0)
            }
            .ran(),
            "1h 2m"
        );
        assert_eq!(
            End {
                status: None,
                ..end(0)
            }
            .in_words(),
            "and `wait` could not say how"
        );
    }

    #[test]
    fn an_unsplit_data_dir_hands_the_daemon_its_sessions_db() {
        let dir = std::env::temp_dir().join(format!("letibot-store-in-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        assert_eq!(store_in(&dir), dir, "an empty dir is a new data directory");
        std::fs::write(dir.join("sessions.db"), b"").expect("old store");
        assert_eq!(
            store_in(&dir),
            dir.join("sessions.db"),
            "unsplit: the old file"
        );
        std::fs::write(dir.join("shared.db"), b"").expect("split store");
        assert_eq!(store_in(&dir), dir, "split: the directory");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The store follows `$XDG_DATA_HOME` before `$HOME`, as the daemon's lifecycle does: a run
    /// with a data home of its own must never resolve the operator's store.
    #[test]
    fn the_data_dir_is_xdg_data_home_first() {
        let some = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(
            data_dir_of(some("/tmp/x/data"), some("/home/op")).unwrap(),
            Path::new("/tmp/x/data/letibot")
        );
        assert_eq!(
            data_dir_of(None, some("/home/op")).unwrap(),
            Path::new("/home/op/.local/share/letibot")
        );
        // A relative value is ignored, as the XDG spec says.
        assert_eq!(
            data_dir_of(some("rel"), some("/home/op")).unwrap(),
            Path::new("/home/op/.local/share/letibot")
        );
        assert!(data_dir_of(None, None).is_err());
    }

    /// The key is the shell's key. These four values are the same ones
    /// `crates/letibot/src/launcher.rs` asserts against; if they ever disagree, the bridge and
    /// the launcher are talking about two different sockets for one folder.
    #[test]
    fn the_key_matches_what_the_launcher_derives() {
        for (workspace, want) in [
            ("/home/dead/Projects/letibot", "42ce9f1aae08"),
            ("/home/dead/Projects/dbtest/pg-noop", "5a0a8f3c88f8"),
            ("/home/dead", "7a22aa3b1a21"),
            ("/home/dead/.emacs.d", "9f6194e2446d"),
        ] {
            assert_eq!(
                key(Path::new(workspace)),
                want,
                "a different key from the launcher's names a socket no daemon listened on"
            );
        }
    }

    /// The socket is the key plus one suffix, under the rundir - the whole contract of "which
    /// daemon belongs to this folder". Built from a literal key rather than from `resolve`,
    /// because a test that needed the operator's own checkouts would be reporting its box.
    #[test]
    fn the_socket_is_the_key_under_the_rundir() {
        assert_eq!(
            socket_in(Path::new("/run/user/1000/letibot"), "42ce9f1aae08"),
            Path::new("/run/user/1000/letibot/42ce9f1aae08.sock")
        );
        assert_eq!(
            key(Path::new("/home/dead/Projects/letibot")),
            "42ce9f1aae08"
        );
    }

    /// A daemon value for the flag tests, spelled out rather than resolved: no filesystem,
    /// no environment, no `$HOME`.
    fn a_daemon() -> Daemon {
        Daemon {
            workspace: PathBuf::from("/home/dead/Projects/letibot"),
            key: "42ce9f1aae08".into(),
            socket: PathBuf::from("/run/user/1000/letibot/42ce9f1aae08.sock"),
            log: PathBuf::from("/home/dead/logs/harnessd-42ce9f1aae08.log"),
            store: PathBuf::from("/home/dead/.local/share/letibot/sessions.db"),
            placement: Some(Placement::Host),
            started: false,
        }
    }

    /// A folder that does not exist is refused by name, never hashed into an empty
    /// workspace: the shell's own guard exists because that failure rejoined another
    /// project's daemon.
    #[test]
    fn a_folder_that_is_not_there_is_refused() {
        let e = resolve(Path::new("/definitely/not/a/checkout")).expect_err("refused");
        assert!(e.contains("definitely/not/a/checkout"), "{e}");
    }

    /// A daemon the bridge opens needs the host coordinator, so the bridge asks the launcher
    /// for it with `--room`, and a launcher that fails is a sentence.
    #[test]
    fn the_bridge_asks_the_launcher_for_a_coordinator() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-ensure-room-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let log = dir.join("asked");
        let launcher = dir.join("letibot");
        letibot_tools::testing::write_stub(
            &launcher,
            &format!("#!/bin/sh\necho \"$@\" >> {}\n", log.display()),
        );
        assert_eq!(ensure_room(&launcher), Ok(()));
        // `write_stub` probes the script with no arguments, which logs an empty line first.
        let asked = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|l| *l == "--room")
            .count();
        assert_eq!(asked, 1);

        let failing = dir.join("letibot-bad");
        letibot_tools::testing::write_stub(&failing, "#!/bin/sh\nexit 3\n");
        assert!(ensure_room(&failing).is_err());
    }

    /// A daemon the bridge started is waited for, and is still nobody's child to kill. The
    /// child is started in a session of its own, so the bridge going away leaves it running; and
    /// when it exits it is REAPED - `kill(pid, 0)` answers `ESRCH`, not `0`.
    #[test]
    fn a_daemon_the_bridge_started_is_reaped_when_it_exits() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = letibot_sessionlog::testing::scratch_root()
            .join(format!("letibot-reap-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("harnessd");
        // Two seconds: long enough to be seen alive and in its own session, short enough not to
        // hold the suite - and nothing at all with no arguments, which is the probe `write_stub`
        // runs. Written through that helper because write-then-exec races every fork in this binary.
        letibot_tools::testing::write_stub(&script, "#!/bin/sh\n[ $# -eq 0 ] && exit 0\nsleep 2\n");

        let d = Daemon {
            workspace: dir.clone(),
            key: "reap00000000".into(),
            socket: dir.join("daemon.sock"),
            log: dir.join("daemon.log"),
            store: dir.join("sessions.db"),
            placement: None,
            started: false,
        };
        let (pid, _) = spawn(
            &script,
            &d,
            None,
            "writes-allowed",
            &Placement::Host,
            None,
            None,
        )
        .expect("the script starts");
        let pid = pid as libc::pid_t;

        // Its own session, so nothing the bridge's process group is sent reaches it: a bridge
        // that exited would leave this daemon running, which is the property `setsid` is for.
        // SAFETY: `getsid` reads a kernel table and cannot fail for a live pid of ours.
        let sid = unsafe { libc::getsid(pid) };
        assert_eq!(
            sid, pid,
            "a daemon the bridge started must be in a session of its own (got {sid}), or the \
             reaper would be killing what it is only supposed to wait for"
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        // SAFETY: `kill` with signal 0 only asks whether the process exists.
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the reaper must not shorten the daemon's life: it waits, it does not own"
        );

        // And it is reaped when it goes. A zombie answers `kill(pid, 0)` with 0 - it is still
        // in the process table - so this is the assertion the defect fails, and it fails by
        // running out of deadline rather than by passing a zombie off as a process.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            // SAFETY: as above.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pid {pid} is still in this process's table ten seconds after it exited: that \
                 is a `<defunct>` harnessd, which is what every daemon the bridge stopped used to \
                 leave behind. The wait belongs in `reap`."
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A package daemon starts in its own scope under `letibot.slice` with the runtime bound, so
    /// the user manager ends it an hour past the hard TTL even with every letibot process wedged.
    #[test]
    fn the_daemon_spawner_exports_a_runtime_bound() {
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-bound-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let asked = dir.join("said");
        let run = dir.join("systemd-run");
        letibot_tools::testing::write_stub(
            &run,
            &format!(
                "#!/bin/sh\n[ $# -eq 0 ] && exit 0\necho \"$@\" >> {}\n\
                 while [ $# -gt 0 ] && [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
                asked.display()
            ),
        );
        let script = dir.join("harnessd");
        letibot_tools::testing::write_stub(&script, "#!/bin/sh\nexit 0\n");
        assert!(scope_takes_bound(&run), "the stub manager takes the bound");
        let d = Daemon {
            workspace: dir.clone(),
            key: "bound0000000".into(),
            socket: dir.join("daemon.sock"),
            log: dir.join("daemon.log"),
            store: dir.join("sessions.db"),
            placement: None,
            started: false,
        };
        let mut child = start_with(
            Some(&run),
            &script,
            &d,
            None,
            "writes-allowed",
            &Placement::Host,
            None,
            Some(&super::super::rooms::seat()),
        )
        .expect("the daemon starts");
        assert!(
            child.wait().expect("waited").success(),
            "the scope ran the daemon"
        );
        let said = std::fs::read_to_string(&asked).expect("the manager was asked");
        let start = said
            .lines()
            .find(|l| l.contains("--unit"))
            .expect("a scope for the daemon");
        assert!(start.contains("--slice letibot.slice"), "{start}");
        assert!(
            start.contains(&format!("RuntimeMaxSec={}", 25 * 60 * 60)),
            "the bound is the hard TTL plus an hour: {start}"
        );
        assert!(
            start.contains("--parent-seat"),
            "and runs the package daemon: {start}"
        );
        // A standing owner is exempt from the hard TTL, and this bound IS that TTL's backstop: the
        // user manager ending a monitor package's daemon an hour later is the same silent death.
        let store = crate::store::open(&d.store, "owner", None).expect("the store");
        let mut row = letibot_tokencore::store::OwnerRow::live(
            "s-standing",
            letibot_tokencore::store::OwnerKind::Package,
            None,
            1,
        );
        row.standing = true;
        store.put_owner(&row).expect("the standing row");
        let mut second = start_with(
            Some(&run),
            &script,
            &d,
            None,
            "writes-allowed",
            &Placement::Host,
            Some("s-standing"),
            Some(&super::super::rooms::seat()),
        )
        .expect("the standing daemon starts");
        assert!(second.wait().expect("waited").success());
        let said = std::fs::read_to_string(&asked).expect("the manager was asked twice");
        let standing = said
            .lines()
            .find(|l| l.contains("--unit") && l.contains("s-standing"))
            .expect("a scope for the standing daemon");
        assert!(
            standing.contains("--slice letibot.slice"),
            "it still runs in its own scope: {standing}"
        );
        assert!(
            !standing.contains("RuntimeMaxSec"),
            "the bound the owner is exempt from was put on its daemon: {standing}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A package's daemon serves no queue. Without the flag the daemon in a package's
    /// worktree is one of the repository's session daemons, takes its lease and tells the
    /// package's model to fix `main`. Asserted on the argument list, not on a started daemon.
    #[test]
    fn every_daemon_the_bridge_starts_serves_no_queue() {
        let d = a_daemon();
        for model in [None, Some("deepseek"), Some("qwen-3.8-27b")] {
            let args = daemon_args(&d, model, "writes-allowed", &Placement::Host, None);
            assert!(
                args.iter().any(|a| a == "--no-queue"),
                "a daemon started without --no-queue claims the repository's lease: {args:?}"
            );
        }
    }

    /// `claude` is the engine a session's `/models` moves to, never the metered `--provider` the
    /// resolver reads it as: a package daemon started for it carries no provider at all.
    #[test]
    fn a_claude_start_names_no_provider_to_the_daemon() {
        let d = a_daemon();
        for model in ["claude", "claude/opus"] {
            let args = daemon_args(&d, Some(model), "allow-all", &Placement::Host, None);
            assert!(
                !args.iter().any(|a| a == "--provider" || a == "--model"),
                "{model}: {args:?}"
            );
        }
    }

    /// The same for Codex: the engine word is not a provider or a local binding to the daemon.
    #[test]
    fn a_codex_start_names_no_provider_to_the_daemon() {
        let d = a_daemon();
        for model in ["codex", "codex/gpt-5.3-codex"] {
            let args = daemon_args(&d, Some(model), "read-only", &Placement::Host, None);
            assert!(
                !args.iter().any(|a| a == "--provider" || a == "--model"),
                "{model}: {args:?}"
            );
        }
    }

    /// A package is the seat's child, and the daemon is told the seat's ID rather than the label it
    /// is drawn by: the id is what a session created later in a running daemon carries as its parent,
    /// so both halves of one seat are read as one seat - and both are in the one project's room.
    #[test]
    fn every_daemon_the_bridge_starts_names_its_parent_seat() {
        let d = a_daemon();
        let args = daemon_args(&d, None, "writes-allowed", &Placement::Host, None);
        let at = args
            .iter()
            .position(|a| a == "--parent-seat")
            .unwrap_or_else(|| panic!("no --parent-seat: {args:?}"));
        let said = args.get(at + 1).cloned().unwrap_or_default();
        let id =
            letibot_room::SeatId::parse(&said).unwrap_or_else(|| panic!("not a seat id: {said:?}"));
        assert!(
            id.local().starts_with("cc-"),
            "a bridge's seat is `cc-…`: {said:?}"
        );
        assert_eq!(said, super::super::rooms::seat(), "the seat it speaks as");
    }

    /// A provider is `--provider NAME`; anything else is the local binding `--model`. A bridge
    /// that invented `--model deepseek` would bind a local alias no server serves.
    #[test]
    fn a_provider_is_a_provider_and_a_model_is_a_binding() {
        let d = a_daemon();
        let args = daemon_args(
            &d,
            Some("deepseek"),
            "writes-allowed",
            &Placement::Host,
            None,
        );
        assert!(
            args.windows(2).any(|w| w == ["--provider", "deepseek"]),
            "{args:?}"
        );
        assert!(!args.iter().any(|a| a == "--model"), "{args:?}");
        let args = daemon_args(
            &d,
            Some("qwen-3.8-27b"),
            "writes-allowed",
            &Placement::Host,
            None,
        );
        assert!(
            args.windows(2).any(|w| w == ["--model", "qwen-3.8-27b"]),
            "{args:?}"
        );
        assert!(!args.iter().any(|a| a == "--provider"), "{args:?}");
        let args = daemon_args(
            &d,
            Some("deepseek/deepseek-chat"),
            "writes-allowed",
            &Placement::Host,
            None,
        );
        assert!(
            args.windows(2).any(|w| w == ["--provider", "deepseek"]),
            "{args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--model", "deepseek-chat"]),
            "{args:?}"
        );
        // No model named at all: neither flag, and the daemon's own choice stands.
        let args = daemon_args(&d, None, "writes-allowed", &Placement::Host, None);
        assert!(
            !args.iter().any(|a| a == "--provider" || a == "--model"),
            "{args:?}"
        );
    }

    /// A host is `--host NAME` on the daemon this call starts, and nothing when no host was
    /// asked for. The flag rather than a bridge-side backend: the placement is one fact of the
    /// daemon, and a bridge that ran ssh itself would be a second implementation of it.
    #[test]
    fn a_host_is_the_flag_the_daemon_is_started_with() {
        let d = a_daemon();
        let args = daemon_args(
            &d,
            None,
            "writes-allowed",
            &Placement::Remote("lab2x1".into()),
            None,
        );
        assert!(
            args.windows(2).any(|w| w == ["--host", "lab2x1"]),
            "a placement on a host must reach the daemon as --host: {args:?}"
        );
        // And once: two names would be one flag too many for harnessd's own parse.
        assert_eq!(
            args.iter().filter(|a| *a == "--host").count(),
            1,
            "{args:?}"
        );
        let args = daemon_args(&d, None, "writes-allowed", &Placement::Host, None);
        assert!(
            !args.iter().any(|a| a == "--host"),
            "a session on this box must not be started with a host: {args:?}"
        );
    }

    /// A VM on a host is BOTH asks, which is the one thing this module has to spell exactly:
    /// `--host NAME` alone is a session on that machine and `--where firecode` alone is a VM on
    /// this box, and harnessd reads the pair as a VM on the machine.
    #[test]
    fn a_vm_on_a_host_is_both_flags() {
        let d = a_daemon();
        let args = daemon_args(
            &d,
            None,
            "writes-allowed",
            &Placement::RemoteVm("lab2x1".into()),
            None,
        );
        assert!(
            args.windows(2).any(|w| w == ["--host", "lab2x1"]),
            "{args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--where", "firecode"]),
            "{args:?}"
        );
        // And a VM here is `--where firecode` alone: a host nobody named must not be invented.
        let args = daemon_args(&d, None, "writes-allowed", &Placement::Firecode, None);
        assert!(
            args.windows(2).any(|w| w == ["--where", "firecode"]),
            "{args:?}"
        );
        assert!(!args.iter().any(|a| a == "--host"), "{args:?}");
    }

    /// A daemon already up for the folder is joined only when it says it is placed where this
    /// call asked. A package must not end up running on the wrong machine because a daemon
    /// somebody else started happened to be listening, and it is not this call's to stop it.
    #[test]
    fn a_daemon_already_up_is_joined_only_where_this_call_asked() {
        let (d, _listener, dir) = a_listening_daemon("joined-only", "host");
        // Asked for this box, and it says it is on this box: joined, and not started.
        let joined = ensure_here(d.clone(), None, "writes-allowed", &Placement::Host)
            .expect("a daemon on this box is the daemon this call asked for");
        assert!(!joined.started, "nothing was started: it was already up");

        // Asked for a host: refused, naming where it actually is and how to stop it.
        let e = ensure_here(
            d.clone(),
            None,
            "writes-allowed",
            &Placement::Remote("lab2x1".into()),
        )
        .expect_err("a daemon running the tools here is not the one a host call asked for");
        assert!(e.contains("its tools run on this box"), "{e}");
        assert!(
            e.contains("letibot --stop"),
            "a refusal must say how to get what it wanted: {e}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon placed on a host is joined by a call that asked for that host, and by nothing
    /// else - the other direction of the test above: a call asking for this box joining a
    /// daemon whose tools are on `lab2x1` would run *nothing* here.
    #[test]
    fn a_daemon_placed_on_a_host_is_not_joined_as_this_box() {
        let (d, _listener, dir) = a_listening_daemon("host-only", "host:lab2x1");
        let asked = Placement::Remote("lab2x1".into());
        assert!(
            ensure_here(d.clone(), None, "writes-allowed", &asked).is_ok(),
            "the same host is the same placement, and is joined"
        );
        let e = ensure_here(d.clone(), None, "writes-allowed", &Placement::Host)
            .expect_err("this box is not where that daemon runs the tools");
        assert!(e.contains("its tools run on `lab2x1`"), "{e}");
        let other = Placement::Remote("lab2x2".into());
        let e = ensure_here(d, None, "writes-allowed", &other).expect_err("another machine");
        assert!(e.contains("lab2x1"), "{e}");
        assert!(e.contains("lab2x2"), "the refusal says what was asked: {e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon that recorded nothing is refused in both directions - `None` is *unknown*,
    /// never *local*: an older build, or a `.placement` left by a daemon that is gone. The
    /// refusal says which file it looked at, so the person who must stop it can see why.
    #[test]
    fn a_daemon_that_recorded_nothing_is_not_taken_for_this_box() {
        let (d, _listener, dir) = a_listening_daemon("no-record", "");
        let e = ensure_here(d.clone(), None, "writes-allowed", &Placement::Host)
            .expect_err("nothing recorded is not an answer");
        assert!(e.contains("recorded no placement"), "{e}");
        assert!(e.contains("letibot --stop"), "{e}");
        assert!(
            e.contains(".placement"),
            "the refusal names the file it read: {e}"
        );
        let e = ensure_here(
            d,
            None,
            "writes-allowed",
            &Placement::Remote("lab2x1".into()),
        )
        .expect_err("nothing recorded is not an answer for a host either");
        assert!(e.contains("recorded no placement"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A daemon value for a folder with a real socket bound at it and, when `record` is not
    /// empty, a placement record beside it. The listener is returned so it outlives the calls:
    /// dropping it would leave a socket nobody accepts on, which is a different test.
    fn a_listening_daemon(
        tag: &str,
        record: &str,
    ) -> (Daemon, std::os::unix::net::UnixListener, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = letibot_sessionlog::testing::scratch_root().join(format!(
            "letibot-place-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let socket = dir.join("daemon.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("a socket binds");
        if !record.is_empty() {
            letibot_sessionlog::placement::write(&socket, record).expect("the record is written");
        }
        let d = Daemon {
            workspace: dir.clone(),
            key: "place0000000".into(),
            socket,
            log: dir.join("daemon.log"),
            store: dir.join("sessions.db"),
            placement: letibot_sessionlog::placement::read(&dir.join("daemon.sock"))
                .and_then(|s| Placement::parse(&s).ok()),
            started: false,
        };
        (d, listener, dir)
    }
}
