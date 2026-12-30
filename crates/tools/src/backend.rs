//! The execution-backend interface: the one seam every built-in reaches the world
//! through, and through nothing else. [`HostBackend`] implements read, list, stat and
//! write; `run` only once a boundary exists, because a boundary is a substrate.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

/// Distinguishes the temp files two concurrent writes create in one directory.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A command to run. `run(cmd, cwd, env)` in the shape the plan names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// argv, not a shell string. A shell string is a parser somebody else owns.
    pub argv: Vec<String>,
    /// Relative to the backend's root.
    pub cwd: String,
    /// Additions to the environment, in a fixed order so a run is reproducible.
    pub env: Vec<(String, String)>,
}

/// What a run produced. Bytes, not `String`: a command that emits invalid UTF-8 is
/// a command, not an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit: i32,
}

/// How long one synchronous run may take before the seam stops waiting for it. Six hundred
/// seconds, the bound `HostBackend::run` has always carried, named once so an answer can say
/// which bound it met.
pub const HOST_RUN_BOUND: std::time::Duration = std::time::Duration::from_secs(600);

/// What a bounded run answered: the command's own answer, or the fact that it is still running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Finished(Output),
    /// It met the bound and is still going. Its output so far is here, and so is the file it
    /// keeps going to — the bytes a caller used to lose while being told nothing had run.
    Running(Deferred),
}

/// A run that is still running when the caller stopped waiting for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deferred {
    pub job: String,
    /// Every byte it had produced at the bound.
    pub stdout: Vec<u8>,
    /// The file its output keeps going into, when this session has a scratch directory to spill
    /// to. `None` says the output is only what is here, and that the run ends with the turn.
    pub output_file: Option<String>,
    pub ran_for: std::time::Duration,
    pub bound: std::time::Duration,
    /// What owns its lifetime now, and for how long.
    pub kept_in: String,
}

impl Deferred {
    /// The sentence a caller whose signature has no room for a running job hands back. It used
    /// to be "nothing was run", which was false in both directions.
    pub fn said(&self) -> String {
        match &self.output_file {
            Some(f) => format!(
                "`{}` did not finish inside {:?} and is still running in {}; its output so far is \
                 what this call returned and it keeps going to `{}`. Read the rest with another \
                 call, or stop the job by name.",
                self.job, self.bound, self.kept_in, f
            ),
            None => format!(
                "`{}` did not finish inside {:?} and is still running in {}; there is no scratch \
                 directory to spill it to, so its output is only what was captured before the \
                 bound.",
                self.job, self.bound, self.kept_in
            ),
        }
    }
}

/// One entry from `list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// Path relative to the backend root, using `/`.
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub bytes: u64,
    /// When the file was last written, in whole seconds since the Unix epoch, and `None` for a
    /// substrate that cannot answer. A reader that needs an age reads it here rather than
    /// stat'ing the file a second time, which over ssh is a round trip per note.
    pub modified: Option<u64>,
}

/// A file's mtime in whole seconds, for [`DirEntry::modified`]. A filesystem that answers no time,
/// or one stamped before 1970, has no answer rather than a zero.
fn modified_secs(meta: &std::fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

#[derive(Debug)]
pub enum BackendError {
    /// The path does not exist. Distinguished from every other failure because
    /// a miss is where the tool has to help, and "does not exist" is the miss.
    NotFound(String),
    /// The path resolves outside the backend's root.
    Outside(String),
    /// The path is inside this session's boundary but masked by it: the sentence says why and
    /// names the key that would change it, so a tool and a command refuse a path alike.
    Fenced(String),
    NotADirectory(String),
    IsADirectory(String),
    /// Named, so a substrate that lacks an operation says which one.
    Unsupported(&'static str),
    Io(String),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::NotFound(p) => write!(f, "no such path: {p}"),
            BackendError::Outside(p) => write!(f, "path resolves outside the session root: {p}"),
            BackendError::Fenced(why) => write!(f, "{why}"),
            BackendError::NotADirectory(p) => write!(f, "not a directory: {p}"),
            BackendError::IsADirectory(p) => write!(f, "is a directory: {p}"),
            BackendError::Unsupported(w) => write!(f, "this backend cannot do that: {w}"),
            BackendError::Io(e) => write!(f, "io: {e}"),
        }
    }
}

impl std::error::Error for BackendError {}

/// The seam: host or firecode, with nothing above it changing.
pub trait ExecBackend: Send + Sync {
    /// `run(cmd, cwd, env) -> (stdout, stderr, exit)`.
    fn run(&self, cmd: &Command) -> Result<Output, BackendError>;

    /// [`ExecBackend::run`] with the bound the caller names, and an answer that can say *still
    /// running* and hand over the run rather than losing it. A backend whose commands are not
    /// jobs cannot keep one and runs it to its end, which is every backend but the host's.
    fn run_deferrable(
        &self,
        cmd: &Command,
        bound: std::time::Duration,
    ) -> Result<RunOutcome, BackendError> {
        let _ = bound;
        self.run(cmd).map(RunOutcome::Finished)
    }

    /// The boundary this backend's commands run inside, when it has one: the view and the
    /// egress that were measured, not the ones that were asked for. By value, because a grant
    /// can replace it, so it lives behind a lock and cannot be borrowed out of it.
    fn boundary(&self) -> Option<crate::exec::Boundary> {
        None
    }

    /// Why a command here is not confined, when confinement was wanted and is not there. `None`
    /// means no question was asked, which is a different fact from asked and unanswerable.
    fn boundary_refusal(&self) -> Option<String> {
        None
    }

    /// Bind a path into this session's view, after somebody decided it may be. Refusing is the
    /// right answer for a backend with no view, and a refusal rather than a silent success so
    /// that a caller never reports a grant nobody made. Returns the view as it now stands.
    fn grant_into_view(
        &self,
        _path: &Path,
        _writable: bool,
        _why: &str,
    ) -> Result<String, BackendError> {
        Err(BackendError::Io(
            "this backend has no project-scoped view to widen".into(),
        ))
    }

    /// Unbind a path an earlier grant put in this session's view. Commands already running
    /// keep the namespace they started in. The default refuses, as [`Self::grant_into_view`] does.
    fn revoke_from_view(&self, _path: &Path) -> Result<String, BackendError> {
        Err(BackendError::Io(
            "this backend has no project-scoped view to narrow".into(),
        ))
    }

    /// The places a command here could write, at their own host paths: what this session's view
    /// holds read-write. Read by [`crate::created`] to tell a tree the command made itself from one
    /// that was already there. Empty for a backend whose writes are not on this host's filesystem -
    /// a VM's copy and another machine's checkout are the child's own tree there.
    fn writable_places(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Re-decide the network a command gets, after the point moved. The argv was built at probe
    /// time, so a session that widened keeps the empty namespace it opened with and one that
    /// narrowed keeps the host's network. `Ok(None)` where this backend's network is not the
    /// session's to move - a VM, another machine, a host with no view.
    fn reseat_egress(
        &self,
        _egress: crate::exec::confine::Egress,
    ) -> Result<Option<String>, BackendError> {
        Ok(None)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError>;

    /// The same answers as [`Self::read`], for a whole page of paths, in one call: the seam a
    /// backend whose `read` is a round trip overrides, and the default is the per-file loop.
    /// `Err` means the channel failed and says nothing about any path, so fall back to `read`.
    fn read_many(
        &self,
        paths: &[&str],
    ) -> Result<Vec<Result<Vec<u8>, BackendError>>, BackendError> {
        Ok(paths.iter().map(|p| self.read(p)).collect())
    }

    /// Replace a file's contents. Required to be atomic, as part of the interface: a
    /// half-written file is one whose contents nobody can predict. Missing parent directories
    /// are created.
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), BackendError>;

    /// The process host, when this backend can start a process whose lifetime is owned by
    /// something. `None` by default, and that default is the whole safety property: no backend
    /// gains an exec path by this method existing. A cgroup bounds a lifetime, not a view.
    fn processes(&self) -> Option<&dyn crate::exec::ProcessHost> {
        None
    }

    /// The same host as an owned handle, for a watcher that outlives the call that noticed the
    /// job. No default, so a backend that can start processes must say so here too, or its jobs
    /// run unwatched.
    fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>>;

    /// A tool's `cwd` argument - relative to where the session sits - in the form
    /// [`crate::exec::ProcessHost::spawn`] wants it: relative to the root. The
    /// identity by default; a backend whose root and workspace differ maps it.
    fn workdir(&self, cwd: &str) -> Result<String, BackendError> {
        Ok(cwd.to_string())
    }

    /// Whether [`ExecBackend::write`] can do anything. Defaults to `false`, the same fail-closed
    /// default the gate keeps one layer up, so that a tool's refusal can name which of the two
    /// gates stopped it.
    fn is_writable(&self) -> bool {
        false
    }

    /// Why this session's boundary denies a file tool `path`, in the boundary's own words. The
    /// file operations above refuse with it; a tool that walks asks here FIRST, because a walk
    /// whose every `list` failed reads as an empty directory and not as a refusal.
    fn file_refusal(&self, _path: &str) -> Option<String> {
        None
    }

    /// Would this session's own `read` show `path`? Two facts, because either alone lies:
    /// [`Self::file_refusal`] is silent about a path outside a confined root (its `resolve`
    /// answers `Outside`, which a caller reading it as "no refusal" takes for a yes), and a wide
    /// root's fence refuses the letibot store by name. A harness that hands the model a note to
    /// fetch must ask this first: the notes are read off the daemon's disk, which no session's
    /// view reaches, so a `read` of one is refused.
    fn reads(&self, path: &std::path::Path) -> bool {
        if let Some(root) = self.root_path() {
            let root = std::path::Path::new(&root);
            if root.is_absolute() && root != std::path::Path::new("/") && !path.starts_with(root) {
                return false;
            }
        }
        self.file_refusal(&path.display().to_string()).is_none()
    }

    /// The backend's root as a path a caller may compare an argument against. `None` by
    /// default, because a substrate with no host path would make
    /// [`crate::runtime::GateCall::path_is_inside`] answer about a filesystem it is not looking at.
    fn root_path(&self) -> Option<String> {
        None
    }

    /// Where a relative path starts, as this backend is actually configured. Not
    /// [`Self::root_path`]: an unconfined session's root is `/`, which answers whether a path is
    /// inside the boundary and not which directory the session is working in.
    fn workspace_path(&self) -> Option<String> {
        None
    }

    /// The session's own checkout under any OTHER name this backend gives it. Empty for a session
    /// whose tree has one name. A host with `stable_paths` mounts the tree at a fixed name and keeps
    /// it elsewhere, so a path spelled either way is the session's own work and the gate, which
    /// places a path by name, has to be told both.
    fn workspace_aliases(&self) -> Vec<String> {
        Vec::new()
    }

    /// Which machine the tools run on, when it is not this one. `None` for every backend whose
    /// files are here. [`Self::workspace_path`] answers which directory; over ssh a directory
    /// alone names a path the operator cannot open and a machine the card never mentions.
    fn host_label(&self) -> Option<String> {
        None
    }

    /// The memory of the machine these tools run on, and its name when it is not this one. A
    /// placement reads its own host's `/proc/meminfo`, and a host that does not answer is `None`
    /// rather than the daemon box's figures: a cap sized from the wrong machine is wrong.
    fn machine_memory(&self) -> crate::exec::memory::Machine {
        crate::exec::memory::Machine::here()
    }

    /// The session's scratch directory, where tools put working artifacts too big for the
    /// transcript. Per-session, set by whoever opened the session. `None` by default, so a tool
    /// that wants one gets a refusal rather than a guess - and the gate asks here too, so a session
    /// writes its own overflow without a card; see
    /// [`crate::adjudicate::AdjudicatedGate::with_session_spilldir`].
    fn scratch_dir(&self) -> Option<String> {
        None
    }

    /// The temp directory this session's own commands were given, when the substrate made one for
    /// it: `<owner root>/tmp/session`, bound as a confined command's `/tmp` and removed at
    /// [`Self::close`]. `None` by default, because a substrate that runs the tools on another
    /// machine has no directory of this one's to name - and a path from here would make a write
    /// THERE look like the session's own work. The gate asks here so it can call that directory
    /// the session's own; see
    /// [`crate::adjudicate::AdjudicatedGate::with_session_tmpdir`].
    fn session_tmp(&self) -> Option<String> {
        None
    }

    /// The values this session holds as secrets, for the runtime to mask out of a result the
    /// host never sees. Empty by default: a backend with no seat to ask redacts nothing.
    fn secret_env(&self) -> crate::exec::seat::SecretEnv {
        Default::default()
    }

    /// The directory whose `.env` and `.env.local` every command of this session starts with, when
    /// its files are on THIS machine and `[dotenv] load` is on. `None` by default, and `None` for a
    /// placement whose files are on another machine: there the pairs are settled when it is placed.
    /// The `bash` tool asks once per call ([`crate::dotenv::apply`]), so a file that changed is
    /// picked up without a restart.
    fn dotenv_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// The pairs those files gave, replacing an earlier version of them. Called by
    /// [`crate::dotenv::apply`] alone, and only on a backend whose [`Self::dotenv_dir`] is `Some`.
    fn set_dotenv_env(&self, _pairs: Vec<(String, String)>) {}

    /// The operator's home, as this backend expands a leading `~`. `None` by default, for the
    /// same reason [`Self::root_path`]'s is. The reader that pulls the script an interpreter was
    /// handed asks here rather than reading `$HOME` a second time.
    fn home_path(&self) -> Option<String> {
        None
    }

    /// One directory, not recursive: recursion belongs to the tools, which then works the same
    /// over a tar channel with no `walkdir`. A backend whose `list` is a round trip overrides
    /// [`Self::list_tree`] instead of paying one call per directory.
    fn list(&self, path: &str) -> Result<Vec<DirEntry>, BackendError>;

    /// The tree under `root`, in the order a walk of [`Self::list`] produces: the seam a backend
    /// whose `list` is expensive overrides. An override must return the same entries in the same
    /// order, or a tool's answer would depend on the substrate it ran on.
    fn list_tree(
        &self,
        root: &str,
        limit: usize,
        skip: &dyn Fn(&DirEntry) -> bool,
    ) -> Result<(Vec<DirEntry>, bool), BackendError> {
        if let Some(why) = self.file_refusal(root) {
            return Err(BackendError::Fenced(why));
        }
        let mut out = Vec::new();
        let mut queue = std::collections::VecDeque::from([root.to_string()]);
        let mut truncated = false;
        while let Some(dir) = queue.pop_front() {
            let Ok(entries) = self.list(&dir) else {
                continue;
            };
            for e in entries {
                if skip(&e) {
                    continue;
                }
                if out.len() >= limit {
                    // Bounded, and the caller is told it was bounded. A silent cut is the
                    // failure the truncation rule one layer up refuses.
                    truncated = true;
                    return Ok((out, truncated));
                }
                if e.is_dir {
                    queue.push_back(e.path.clone());
                }
                out.push(e);
            }
        }
        Ok((out, truncated))
    }

    /// Does this path exist, and what is it? `None` for absent.
    fn stat(&self, path: &str) -> Option<DirEntry>;

    /// For `EXPLAIN` and for the head: which substrate the tools are talking to.
    fn describe(&self) -> String;

    /// A head asked to move the running command to the background, and this is the identity of
    /// whoever asked. Taking it clears it, so the `bash` tool acts once. `None` by default: a
    /// backend with no exec path has nothing to move.
    fn promote_requested(&self) -> Option<String> {
        None
    }

    /// A head asked for the OPERATOR's own run to stop (Esc on a `!` line), and this is the job it
    /// named. Taking it clears it, so the run's own `bash` wait loop acts once: it owes the SIGINT,
    /// the grace and the SIGKILL after the interrupt character has gone down the run's terminal.
    /// `None` by default: a backend with no exec path holds no run of the operator's.
    fn run_interrupt_requested(&self) -> Option<String> {
        None
    }

    /// The operator asked this turn to stop. Read, not taken: the turn takes the stop at its next
    /// boundary, after the blocked tool returns. `false` by default.
    fn interrupt_requested(&self) -> bool {
        false
    }

    /// The session is over: release what the backend holds and say where its work went, if
    /// anywhere a caller should know about. `None` by default. A firecode backend brings its VM
    /// down and names the sibling directory the guest's tree landed in.
    fn close(&self) -> Option<String> {
        None
    }

    /// The session is over and there is NOTHING to keep: a child stopped before it ran a turn made
    /// no work, and a copy-back for it spends minutes delivering nothing. Defaults to
    /// [`Self::close`], which is right for every substrate whose closing carries no work.
    fn discard(&self) -> Option<String> {
        self.close()
    }

    /// The session asked for its committed branch to be carried into the tree its working copy
    /// was made from, NOW rather than when its boundary goes away: a check that reads the host's
    /// worktree cannot judge a VM's commits until the VM stops, and the session is still running.
    /// `None` by default — for a session whose tools already run where its work is, there is
    /// nothing to carry. The firecode backend answers with the rescue's own carriage (a bundle
    /// out of the guest over `firecode in`, no network) and fast-forwards the host branch,
    /// refusing with the reason rather than merging when the host moved.
    fn sync_out(&self) -> Option<Result<crate::firecode::keep::Synced, String>> {
        None
    }
}

/// See [`HostBackend::with_interrupt_probe`]. A newtype so the backend keeps its `Debug`.
#[derive(Clone, Default)]
struct InterruptProbe(Option<Arc<dyn Fn() -> bool + Send + Sync>>);

impl std::fmt::Debug for InterruptProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "InterruptProbe(wired)"
        } else {
            "InterruptProbe(none)"
        })
    }
}

/// The host filesystem, confined to a root. Not a sandbox and does not pretend to be one: the
/// smallest thing that makes "a read-only tool never prompts" safe before a boundary exists.
/// [`HostBackend::new`] cannot write and [`HostBackend::writable`] can.
#[derive(Debug, Clone)]
pub struct HostBackend {
    root: PathBuf,
    writable: bool,
    /// The operator's home directory, for expanding a leading `~`. Read once at construction,
    /// so the value is a property of the backend rather than of the calling process.
    home: PathBuf,
    /// Where a RELATIVE path starts: the root for a confined backend, the session's workspace
    /// for one rooted at `/`. Being able to reach the whole host is not the same as starting
    /// there, and a path joined to `/` is how a read came to look from `/home` downwards.
    cwd: PathBuf,
    /// A head asked to move the running command to the background, and this is who.
    /// `None` when no request is pending. Wired by the daemon from the session's
    /// hub; the `bash` tool's wait loop reads it.
    promote: Arc<std::sync::Mutex<Option<String>>>,
    /// A head asked for the operator's own run to stop, and this is the job it named. Wired by the
    /// daemon from the session's hub like `promote`; the run's own `bash` wait loop takes it.
    run_interrupt: Arc<std::sync::Mutex<Option<String>>>,
    /// Whether the operator asked the turn to stop, peeked from the session's hub.
    interrupt: InterruptProbe,
    /// `Some` only via [`HostBackend::executable`]. Shared, because the job table
    /// and the scope tree are session state and a `HostBackend` is cloned freely.
    processes: Option<std::sync::Arc<crate::exec::HostProcesses>>,
    /// The session's scratch directory, set by the daemon. `None` when the session
    /// has no scratch, and a tool that wants one gets a refusal rather than a guess.
    scratch: Option<PathBuf>,
    /// This session's `/tmp`, when its commands run inside a boundary, so that closing the
    /// session can remove what its commands left behind.
    session_tmp: Option<PathBuf>,
    /// The paths this session's boundary denies, applied to the file tools too.
    /// Empty where the session has no boundary: with no view there is nothing to refuse.
    fence: Option<crate::exec::fence::FileFence>,
    /// The secrets this session's seat holds, for a backend with no process host to ask: one with
    /// a host reads them off it, so the two cannot drift.
    secrets: crate::exec::seat::SecretEnv,
    /// `[dotenv] load`: whether a command starts with the project's `.env` and `.env.local`.
    /// `false` from a session opened with the key off, and from a placement whose files are on
    /// another machine (the pairs ride its own spec instead).
    dotenv: bool,
}

/// A tight seat carries no secret door, by design. The marker lets `letibot-secret` say that instead
/// of "not inside a letibot session"; the name is `letibot_secret::NO_DOOR`.
fn seat_env_with_door_note(mut env: Vec<(String, String)>, tight: bool) -> Vec<(String, String)> {
    if tight {
        env.push(("LETIBOT_NO_SECRET_DOOR".to_string(), "tight".to_string()));
    }
    env
}

impl HostBackend {
    /// The one place this backend starts a command: `run` is it with the default bound, the
    /// `host` door is it with its own.
    ///
    /// At the bound the job is PROMOTED to the session scope rather than left for the turn to
    /// reap, and the answer carries the bytes it has. A check run that takes an hour is what this
    /// seam exists for; killing it at ten minutes while saying "nothing was run" is the story in
    /// `docs/check-run-ownership.md`.
    fn run_bounded(
        &self,
        cmd: &Command,
        bound: std::time::Duration,
    ) -> Result<RunOutcome, BackendError> {
        let Some(host) = &self.processes else {
            // Unchanged for every backend that did not ask to be executable, and
            // unchanged in what it says: the boundary is still not here.
            return Err(BackendError::Unsupported(
                "this session's backend cannot start processes, so nothing was run. Opening \
                 a session on a backend that does is a decision about the session, and such \
                 a session also gets a confinement boundary the run happens inside",
            ));
        };
        use crate::exec::{ProcessHost, ScopeKind, SpawnRequest, Waited};
        // argv, not a shell string: `Command` is argv by contract and turning it
        // back into one here would be inventing a quoting policy.
        let joined = cmd
            .argv
            .iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        let cwd = self.workdir(&cmd.cwd)?;
        let id = host
            .spawn(&SpawnRequest {
                command: joined,
                // The backend's own smoke run, named by nobody.
                slug: None,
                cwd,
                scope: ScopeKind::Turn,
                scope_name: None,
                background: false,
                env: cmd.env.clone(),
                // No terminal: this is the synchronous seam a built-in reaches the world
                // through, and its reader is a tool that wants bytes.
                tty: false,
                memory: None,
                env_trailer: false,
            })
            .map_err(|e| BackendError::Io(e.to_string()))?;
        let waited = host
            .wait_job(&id, bound)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        let out = host
            .output(&id, 0, usize::MAX)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        match waited {
            Waited::Deadline { took, .. } => {
                // The command may have ended in the moment between the bound and here. Ask the
                // job rather than assume, or a run that finished at the bound is reported as one
                // still running.
                let still_running = host
                    .job(&id)
                    .is_some_and(|v| matches!(v.state, crate::exec::JobState::Running));
                if !still_running {
                    let out = host
                        .output(&id, 0, usize::MAX)
                        .map_err(|e| BackendError::Io(e.to_string()))?;
                    let exit = match host.job(&id).map(|v| v.state) {
                        Some(crate::exec::JobState::Exited { code }) => code,
                        _ => -1,
                    };
                    return Ok(RunOutcome::Finished(Output {
                        stdout: out.bytes,
                        stderr: Vec::new(),
                        exit,
                    }));
                }
                let promotion = host
                    .promote(
                        &id,
                        ScopeKind::Session,
                        None,
                        letibot_transcript::Backgrounding::Promoted,
                    )
                    .ok();
                let (output_file, kept_in) = match &promotion {
                    Some(p) => (
                        p.output_file.as_ref().map(|f| f.path.clone()),
                        format!("{}", p.to),
                    ),
                    None => (None, "the turn scope, which it ends with".to_string()),
                };
                Ok(RunOutcome::Running(Deferred {
                    job: id.0.clone(),
                    stdout: out.bytes,
                    output_file,
                    ran_for: took,
                    bound,
                    kept_in,
                }))
            }
            Waited::Happened {
                state: Some(crate::exec::JobState::Exited { code }),
                ..
            } => Ok(RunOutcome::Finished(Output {
                stdout: out.bytes,
                stderr: Vec::new(),
                exit: code,
            })),
            // A signal, a kill or no state at all: -1, as every other answer here has said.
            _ => Ok(RunOutcome::Finished(Output {
                stdout: out.bytes,
                stderr: Vec::new(),
                exit: -1,
            })),
        }
    }

    /// Wire the run record into this backend's process host, so a run this session starts is
    /// written down as its own. See [`crate::runowner`].
    pub fn set_run_owner(&self, owner: impl Into<String>, file: impl Into<PathBuf>) {
        if let Some(host) = &self.processes {
            host.set_run_owner(owner, file);
        }
    }

    /// A read-only backend. `write` refuses.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, BackendError> {
        let root = root
            .as_ref()
            .canonicalize()
            .map_err(|e| BackendError::Io(e.to_string()))?;
        let home = std::env::var("HOME").map(PathBuf::from).unwrap_or_default();
        Ok(HostBackend {
            cwd: root.clone(),
            root,
            writable: false,
            home,
            promote: Arc::new(std::sync::Mutex::new(None)),
            run_interrupt: Arc::new(std::sync::Mutex::new(None)),
            interrupt: InterruptProbe::default(),
            processes: None,
            scratch: None,
            session_tmp: None,
            fence: None,
            secrets: Default::default(),
            dotenv: true,
        })
    }

    /// What this session's seat holds as secrets, for a backend that has no process host to ask:
    /// one with a host reads them off it, so the two cannot drift.
    pub fn with_secret_env(mut self, secrets: crate::exec::seat::SecretEnv) -> Self {
        self.secrets = secrets;
        self
    }

    /// `[dotenv] load`. `false` is a session opened with the key off: its commands start with no
    /// pair from the project's files, which is all that switch decides.
    pub fn with_dotenv(mut self, load: bool) -> Self {
        self.dotenv = load;
        self
    }

    /// Where relative paths start. Must lie under the root; a `cwd` outside it is
    /// refused, because a relative path could then resolve to something the root
    /// was chosen to exclude.
    pub fn with_cwd(mut self, cwd: impl AsRef<Path>) -> Result<Self, BackendError> {
        let cwd = cwd
            .as_ref()
            .canonicalize()
            .map_err(|e| BackendError::Io(e.to_string()))?;
        if !cwd.starts_with(&self.root) {
            return Err(BackendError::Outside(cwd.display().to_string()));
        }
        self.cwd = cwd;
        Ok(self)
    }

    /// Where relative paths start - see [`HostBackend::with_cwd`].
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Wire the shared "move the running command to the background" channel from the
    /// session's hub. The daemon calls this after construction; a backend a test
    /// built without it simply never sees a request.
    pub fn with_promote_channel(mut self, channel: Arc<std::sync::Mutex<Option<String>>>) -> Self {
        self.promote = channel;
        self
    }

    /// Wire the shared "stop the operator's own run" channel from the session's hub: the job a
    /// head's Esc named, taken by the run's own `bash` wait loop. Same shape as `promote`, for the
    /// same reason: the loop is the one blocked inside the run, and it is the one that can wait.
    pub fn with_run_interrupt_channel(
        mut self,
        channel: Arc<std::sync::Mutex<Option<String>>>,
    ) -> Self {
        self.run_interrupt = channel;
        self
    }

    /// Wire the hub's "a stop is queued" question, so a `bash` wait loop blocked in a call can
    /// end its command instead of holding the stop until the command exits.
    pub fn with_interrupt_probe(
        mut self,
        probe: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.interrupt = InterruptProbe(Some(Arc::new(probe)));
        self
    }

    /// Throttle this session's owner at `bytes` (`memory.high` on its session cgroup): the owner's
    /// share, not a cap - a job's cap is `memory.max` and it is that job's alone. Ignored on a
    /// backend with no processes of its own, which runs nothing.
    pub fn with_owner_memory_high(self, bytes: Option<u64>) -> Self {
        if let Some(host) = &self.processes {
            host.set_owner_memory_high(bytes);
        }
        self
    }

    /// Set the session's scratch directory. Both halves from one call: the tools read it through
    /// [`ExecBackend::scratch_dir`] and the process host writes a promoted run's output there, so
    /// a host pointed elsewhere would be the same defect one layer down.
    pub fn with_scratch_dir(mut self, dir: impl AsRef<Path>) -> Self {
        self.scratch = Some(dir.as_ref().to_path_buf());
        if let Some(host) = &self.processes {
            host.set_scratch_dir(dir.as_ref());
        }
        self
    }

    /// Give this session a tmux server of its own: [`super::exec::tmux::own_server`] builds the
    /// pairs from the session's own directory, and the process host puts them on every command it
    /// starts - the bash tool, a job, a monitor alike, because all three are one spawn.
    pub fn with_tmux_env(self, pairs: Vec<(String, String)>) -> Self {
        if let Some(host) = &self.processes {
            host.set_tmux_env(pairs);
        }
        self
    }

    /// Give this session a `/tmp` that outlives one command, by binding `dir` there: otherwise a
    /// confined session's `/tmp` is a fresh tmpfs per command. A new view and a new probe, because
    /// the argv is built once.
    pub fn with_session_tmp(self, dir: impl AsRef<Path>) -> Result<Self, BackendError> {
        self.with_session_dirs(dir, &[], None)
    }

    /// [`Self::with_session_tmp`], and the session's own directories (`own`: its spill, its
    /// `/tmp` at its own path) read-write in the view with its children's spills read-only, so a
    /// path the session was handed is never outside its view.
    pub fn with_session_dirs(
        mut self,
        dir: impl AsRef<Path>,
        own: &[PathBuf],
        children: Option<crate::exec::confine::ChildSpills>,
    ) -> Result<Self, BackendError> {
        let dir = dir.as_ref().to_path_buf();
        let Some(host) = self.processes.as_ref() else {
            return Ok(self);
        };
        // The boundary that was measured is the basis of the one that replaces it, the view
        // and the egress decision both, so a re-probe cannot quietly change a decision nobody
        // asked it to revisit.
        let Some(boundary) = host.boundary() else {
            return Ok(self);
        };
        let widened = boundary
            .view
            .with_tmp(crate::exec::TmpView::Session(dir.clone()))
            .owning(own, children);
        let confine = crate::exec::confine::probe(widened, boundary.egress)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        host.replace_confinement(confine);
        self.session_tmp = Some(dir);
        Ok(self)
    }

    /// [`Self::with_session_dirs`] over a session's [`crate::lifecycle::OwnView`], and its env on
    /// every confined command: the view and the env come from one value, so they agree.
    pub fn with_own_view(
        self,
        tmp: impl AsRef<Path>,
        own: crate::lifecycle::OwnView,
    ) -> Result<Self, BackendError> {
        let this = self.with_session_dirs(tmp, &own.dirs, Some(own.children))?;
        if let Some(host) = &this.processes
            && !own.env.is_empty()
        {
            host.extend_confined_env(own.env);
        }
        Ok(this)
    }

    /// A backend that can change the operator's tree, spelled as its own constructor so that
    /// `grep -rn 'HostBackend::writable'` finds every place that became possible.
    pub fn writable(root: impl AsRef<Path>) -> Result<Self, BackendError> {
        Ok(HostBackend {
            writable: true,
            ..Self::new(root)?
        })
    }

    /// A backend that can start processes: writable, and unsandboxed. Every process lands in a
    /// cgroup a scope owns and a scope that ends kills it, but a command still runs with this
    /// user's rights over the whole filesystem, so [`ExecBackend::describe`] says NOT CONFINED.
    pub fn executable(root: impl AsRef<Path>) -> Result<Self, BackendError> {
        let base = Self::writable(root)?;
        let host = crate::exec::HostProcesses::new(base.root.clone())
            .map_err(|e| BackendError::Io(e.to_string()))?
            // The operator's own `!` line runs under this one, and `/bin/bash` on a stock Mac
            // is 3.2 while the rc chain `-ic` reads is written for bash 4. Only this
            // constructor: a confined view's `$HOME` is a tmpfs, so the rc there is nobody's.
            .with_console_shell(crate::console_bash::shell());
        Ok(HostBackend {
            processes: Some(std::sync::Arc::new(host)),
            ..base
        })
    }

    /// A backend that can start processes inside a project-scoped boundary: a mount namespace
    /// rooted at this project, a PID namespace, a network namespace with no route out, and a
    /// user namespace. Two independent ways to fail, and the error says which.
    pub fn confined(root: impl AsRef<Path>) -> Result<Self, BackendError> {
        Self::confined_granting(
            root,
            Vec::new(),
            crate::exec::seat::SeatView {
                grants: Vec::new(),
                egress: crate::exec::confine::Egress::Denied,
                env: Vec::new(),
                home: None,
                masked: Vec::new(),
                hidden: Vec::new(),
                firecode_only: Vec::new(),
                secret_env: Default::default(),
            },
        )
    }

    /// A confined backend whose view also holds `grants`. A grant is a decision with a
    /// consequence: a `ReadOnly` path is readable into the transcript too, so `Boundary::describe`
    /// prints that next to each grant. Nothing here decides what to grant; the caller does.
    pub fn confined_granting(
        root: impl AsRef<Path>,
        grants: Vec<crate::exec::confine::Grant>,
        seat: crate::exec::seat::SeatView,
    ) -> Result<Self, BackendError> {
        Self::confined_over(root.as_ref(), root.as_ref(), grants, seat)
    }

    /// Commands confined to `project`'s view while the file tools keep their reach from `files_root`.
    /// `seat` is the view every platform is threaded with: its grants join the caller's, its egress is
    /// the network rule, its env points tools at them.
    pub fn confined_over(
        files_root: impl AsRef<Path>,
        project: impl AsRef<Path>,
        grants: Vec<crate::exec::confine::Grant>,
        seat: crate::exec::seat::SeatView,
    ) -> Result<Self, BackendError> {
        let base = Self::writable(files_root)?;
        let project = Self::writable(project)?.root;
        let mut view = crate::exec::confine::ViewSpec::project_only(project.clone());
        let seat_grants = seat
            .grants
            .into_iter()
            .filter(|g| !grants.iter().any(|h| h.path() == g.path()));
        for g in grants
            .iter()
            .cloned()
            .chain(seat_grants.collect::<Vec<_>>())
        {
            view = view.granting(g);
        }
        // Only the tight view: a top-level session edits its own hooks and config, and a child
        // gets every part of the repository a write could land itself with, one by one.
        // One cover per runtime directory: a mask whose destination a socket's owner removes is a
        // start that fails. A tight seat keeps no door and a wide one keeps only the socket `sudo
        // -A` was given, so the heads' socket and the ssh masters are behind it either way.
        if seat.home.is_none() {
            for p in crate::exec::seat::git_dir_protected(&project) {
                view = view.protecting(p);
            }
            for c in crate::exec::confine::daemon_socket_covers(None) {
                view = view.covering(c.dir, c.kept);
            }
            for p in crate::exec::confine::daemon_sockets_elsewhere(None) {
                view = view.hiding(p);
            }
        } else {
            let given = std::env::var_os("LETIBOT_SOCKET").map(PathBuf::from);
            for c in crate::exec::confine::daemon_socket_covers(given.as_deref()) {
                view = view.covering(c.dir, c.kept);
            }
            for p in crate::exec::confine::daemon_sockets_elsewhere(given.as_deref()) {
                view = view.hiding(p);
            }
        }
        // The seat's fence, at either level: a wide view holds all of it, and a tight one holds
        // whatever a grant lets in — the renderer masks the stores its own view reaches.
        view = view.masking(seat.masked.iter().cloned());
        if let Some(h) = &seat.home {
            for p in crate::exec::seat::wide_protected(h) {
                view = view.protecting(p);
            }
        }
        if let Some(h) = &seat.home {
            // The operator's own home makes this the wide seat: the whole machine, at its own paths.
            view = view
                .with_home(crate::exec::confine::HomeView::Dir(h.clone()))
                .wide();
        }
        let confine = crate::exec::confine::probe(view, seat.egress)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        // A boundary that spares the operator's own `!` line runs it on their real home, rc and
        // all, so it gets the bash that rc is written for - not a stock Mac's `/bin/bash` 3.2.
        let spares = confine.spares_operator();
        let mut host = crate::exec::HostProcesses::confined(base.root.clone(), confine)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        if spares {
            host = host.with_console_shell(crate::console_bash::shell());
        }
        host.set_confined_env(seat_env_with_door_note(seat.env, seat.home.is_none()));
        host.set_secret_env(seat.secret_env);
        Ok(HostBackend {
            processes: Some(std::sync::Arc::new(host)),
            ..base
        })
    }

    /// An executable backend over a chosen process host. The seam tests reach
    /// through, and the one a daemon uses when it wants to declare what it manages
    /// - [`crate::exec::HostProcesses::protect_listener`] - before any tool runs.
    pub fn executable_with(
        root: impl AsRef<Path>,
        host: std::sync::Arc<crate::exec::HostProcesses>,
    ) -> Result<Self, BackendError> {
        Ok(HostBackend {
            processes: Some(host),
            ..Self::writable(root)?
        })
    }

    /// The places this session's commands could write, out of the view that runs: the project, a
    /// home of its own, its `/tmp`, and every read-write grant - "a place the command could write",
    /// which is what [`crate::created`] watches for a tree the command made itself. A wide view
    /// holds the machine and a path outside it is nobody's to refuse, so its only places are the
    /// scratches a session was handed.
    fn writable_places_impl(&self) -> Vec<PathBuf> {
        let Some(view) = self.processes.as_ref().and_then(|h| h.current_view()) else {
            return Vec::new();
        };
        let mut out = vec![view.project.clone()];
        if let crate::exec::confine::HomeView::Dir(h) = &view.home {
            out.push(h.clone());
        }
        if let crate::exec::confine::TmpView::Session(t) = &view.tmp {
            out.push(t.clone());
        }
        out.extend(view.grants.iter().filter_map(|g| match g {
            crate::exec::confine::Grant::ReadWrite { path, .. } => Some(path.clone()),
            _ => None,
        }));
        out.sort();
        out.dedup();
        out
    }

    /// Bind a path into this session's view, now, and re-probe so the boundary described is the
    /// boundary that runs: the argv is built once, at probe time. Commands already running keep
    /// the namespace they started in. Refuses on a backend with no view.
    fn grant_into_view_impl(
        &self,
        path: &Path,
        writable: bool,
        why: &str,
    ) -> Result<String, BackendError> {
        let g = if writable {
            crate::exec::confine::Grant::ReadWrite {
                path: path.to_path_buf(),
                why: why.to_string(),
            }
        } else {
            crate::exec::confine::Grant::ReadOnly {
                path: path.to_path_buf(),
                why: why.to_string(),
            }
        };
        self.reshape_view(|view| view.granting(g)).inspect(|_| {
            // The file tools' half of the SAME step: `read`, `write`, `edit`, `grep` and `glob`
            // ask the fence, not the boundary, so a path bound into the view here and not added
            // there is refused by the next call in the boundary's own words - the operator's
            // card answered `bash` and then `read` of the same tree went out of the view again.
            if let Some(fence) = &self.fence {
                fence.granting(path, writable);
            }
        })
    }

    /// The view rebuilt by `change` and re-probed, so the boundary described is the one that runs.
    fn reshape_view(
        &self,
        change: impl FnOnce(crate::exec::confine::ViewSpec) -> crate::exec::confine::ViewSpec,
    ) -> Result<String, BackendError> {
        let Some(host) = self.processes.as_ref() else {
            return Err(BackendError::Io(
                "this backend starts no processes, so it has no view to grant into".into(),
            ));
        };
        let Some(view) = host.current_view() else {
            return Err(BackendError::Io(
                "this session has no project-scoped view, so there is nothing to widen: what a command here can reach is already what this user can reach"
                    .into(),
            ));
        };
        let widened = change(view);
        // A grant widens the files, never the network decision the session was opened with.
        let egress = host
            .boundary()
            .map(|b| b.egress)
            .unwrap_or(crate::exec::confine::Egress::Denied);
        let confine = crate::exec::confine::probe(widened, egress)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        let described = crate::exec::Confinement::describe(&*confine);
        host.replace_confinement(confine);
        Ok(described)
    }

    /// The process host, concretely, for a caller that needs to end a scope or
    /// read the reap log - neither of which is a tool call.
    pub fn host_processes(&self) -> Option<&std::sync::Arc<crate::exec::HostProcesses>> {
        self.processes.as_ref()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Override the home directory used to expand a leading `~`, so a test can pin the home and
    /// a session's `~` is a property of the session rather than of the process.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = home.into();
        self
    }

    /// Give the file tools the same fence the shell has: a path the view masks is denied to
    /// `read`, `write`, `edit`, `grep` and `glob` too, with the boundary's own words.
    pub fn with_file_fence(mut self, fence: crate::exec::fence::FileFence) -> Self {
        self.fence = (!fence.is_empty()).then_some(fence);
        self
    }

    /// Why the boundary denies this path to a file tool, resolved the way an operation would.
    fn fenced(&self, p: &Path, write: bool) -> Result<(), BackendError> {
        match self.fence.as_ref().and_then(|f| f.refusal(p, write)) {
            Some(why) => Err(BackendError::Fenced(why)),
            None => Ok(()),
        }
    }

    /// Resolve a tool-supplied path inside the root, following symlinks as it goes: a check
    /// `canonicalize` skips for a path that does not exist is not a check. Lexical normalisation
    /// first, then [`resolve_under`] walks down from the root requiring containment at each step.
    pub fn resolve(&self, path: &str) -> Result<PathBuf, BackendError> {
        // A leading `~` is the operator's home, read the way a shell reads it.
        // opencode expands it, and a path the model writes as `~/x` must not resolve
        // to a literal directory named `~` under the root.
        let expanded = expand_tilde(path, &self.home);
        let given = Path::new(&expanded);
        // A relative path starts where the session sits, not at the root: the two
        // differ only for a backend rooted at `/`, and there the difference is the
        // whole workspace.
        let given = if given.is_absolute() {
            given.to_path_buf()
        } else {
            self.cwd.join(given)
        };
        let rel = match given.strip_prefix(&self.root) {
            Ok(r) => r.to_path_buf(),
            Err(_) if given.is_absolute() => match relative_to_root(&given, &self.root) {
                Some(r) => r,
                None => return Err(BackendError::Outside(path.to_string())),
            },
            Err(_) => given.to_path_buf(),
        };

        resolve_under(&self.root, &rel).ok_or_else(|| BackendError::Outside(path.to_string()))
    }

    /// The path a tool should show back to the model: relative to the root, `/`
    /// separated. Absolute host paths in a tool result are the same staleness
    /// the description lint refuses.
    pub fn display(&self, p: &Path) -> String {
        // Under the workspace, relative to it; elsewhere under a `/` root, the
        // absolute path - `home/dead/x` with the slash stripped is a path that
        // resolves to nothing when the model hands it back.
        let shown = match p.strip_prefix(&self.cwd) {
            Ok(r) => r,
            Err(_) if self.root == Path::new("/") => p,
            Err(_) => p.strip_prefix(&self.root).unwrap_or(p),
        };
        shown.to_string_lossy().replace('\\', "/")
    }
}

impl ExecBackend for HostBackend {
    /// The same view, probed again for a network decision that moved with the point. Nothing is
    /// spent when the boundary already holds it, and a host with no view has no network of ours
    /// to decide.
    fn reseat_egress(
        &self,
        egress: crate::exec::confine::Egress,
    ) -> Result<Option<String>, BackendError> {
        let Some(host) = self.processes.as_ref() else {
            return Ok(None);
        };
        let Some(view) = host.current_view() else {
            return Ok(None);
        };
        if host.boundary().is_some_and(|b| b.egress == egress) {
            return Ok(None);
        }
        let confine = crate::exec::confine::probe(view, egress)
            .map_err(|e| BackendError::Io(e.to_string()))?;
        let described = crate::exec::Confinement::describe(&*confine);
        host.replace_confinement(confine);
        Ok(Some(described))
    }

    /// The boundary this backend's commands run inside, read off the process host rather
    /// than off the constructor that was called: a grant replaces the confinement, so the
    /// measured one is the one that answers.
    fn boundary(&self) -> Option<crate::exec::Boundary> {
        self.processes.as_ref().and_then(|p| p.boundary())
    }

    fn grant_into_view(
        &self,
        path: &Path,
        writable: bool,
        why: &str,
    ) -> Result<String, BackendError> {
        self.grant_into_view_impl(path, writable, why)
    }

    fn revoke_from_view(&self, path: &Path) -> Result<String, BackendError> {
        self.reshape_view(|view| view.revoking(path))
    }

    fn writable_places(&self) -> Vec<PathBuf> {
        self.writable_places_impl()
    }

    /// Runs only on a backend built by [`HostBackend::executable`], and even there it runs
    /// through the job machinery: a `Command` that bypassed [`crate::exec`] would be a process
    /// with no scope to reap it and no capture to read afterwards.
    fn run(&self, cmd: &Command) -> Result<Output, BackendError> {
        match self.run_bounded(cmd, HOST_RUN_BOUND)? {
            RunOutcome::Finished(out) => Ok(out),
            // A caller whose signature has no room for "still running" is told that, and where
            // the bytes are. It used to be told nothing had run.
            RunOutcome::Running(d) => Err(BackendError::Io(d.said())),
        }
    }

    fn run_deferrable(
        &self,
        cmd: &Command,
        bound: std::time::Duration,
    ) -> Result<RunOutcome, BackendError> {
        self.run_bounded(cmd, bound)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
        let p = self.resolve(path)?;
        self.fenced(&p, false)?;
        if p.is_dir() {
            return Err(BackendError::IsADirectory(path.to_string()));
        }
        // A FIFO, a socket or a device has no end to read to: `read` blocks until a writer appears,
        // which is forever for a named pipe nobody opened. No deadline inside this process can end
        // that, so the file kind is the bound: a search must never be the thing that waits.
        if let Ok(meta) = std::fs::metadata(&p)
            && !meta.is_file()
        {
            return Err(BackendError::Unsupported(
                "a pipe, a socket or a device: only a regular file has contents a read can finish",
            ));
        }
        std::fs::read(&p).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => BackendError::NotFound(path.to_string()),
            _ => BackendError::Io(e.to_string()),
        })
    }

    /// Atomic by construction: a temp file in the same directory (rename is only atomic within
    /// one filesystem), the original's mode copied onto it, the data synced before the rename and
    /// the directory after, and a symlink followed rather than replaced. No litter on failure.
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), BackendError> {
        use std::io::Write;

        if !self.writable {
            return Err(BackendError::Unsupported(
                "this session's backend was opened read-only (HostBackend::new); \
                 a session that may change files opens it with HostBackend::writable",
            ));
        }
        // `resolve` has already followed every symlink on the way down, including on a path
        // whose tail does not exist. The `canonicalize` is belt and braces for a component that
        // changed since, falling back because a file about to be created has nothing to resolve.
        let resolved = self.resolve(path)?;
        let target = match resolved.canonicalize() {
            Ok(c) if c.starts_with(&self.root) => c,
            Ok(_) => return Err(BackendError::Outside(path.to_string())),
            Err(_) => resolved,
        };
        if target.is_dir() {
            return Err(BackendError::IsADirectory(path.to_string()));
        }
        self.fenced(&target, true)?;
        let Some(dir) = target.parent() else {
            return Err(BackendError::Io(format!("{path} has no parent directory")));
        };
        std::fs::create_dir_all(dir).map_err(|e| BackendError::Io(e.to_string()))?;

        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "out".into());
        // (1) same directory, and a name nothing else will pick.
        let tmp = dir.join(format!(
            ".{name}.letibot-{}-{}.tmp",
            std::process::id(),
            TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let write_it = || -> std::io::Result<()> {
            let mut f = opts.open(&tmp)?;
            f.write_all(bytes)?;
            // (3) the data reaches the disk before the rename publishes it.
            f.sync_all()?;
            drop(f);
            // Inherit the original's mode. A new file gets 0644 rather than the 0600 it was
            // created with: a source file the operator's editor or build cannot read is a
            // surprise elsewhere, and fixed beats umask-derived, which `std` does not expose.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&target)
                    .map(|m| m.permissions().mode())
                    .unwrap_or(0o644);
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
            }
            std::fs::rename(&tmp, &target)?;
            // (4) best effort: a filesystem that will not let us open a directory
            // is not a reason to report a write that succeeded as failed.
            if let Ok(d) = std::fs::File::open(dir) {
                let _ = d.sync_all();
            }
            Ok(())
        };
        match write_it() {
            Ok(()) => Ok(()),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(BackendError::Io(e.to_string()))
            }
        }
    }

    fn is_writable(&self) -> bool {
        self.writable
    }

    fn file_refusal(&self, path: &str) -> Option<String> {
        let resolved = self.resolve(path).ok()?;
        self.fence
            .as_ref()
            .and_then(|f| f.refusal(&resolved, false))
    }

    fn root_path(&self) -> Option<String> {
        Some(self.root.to_string_lossy().to_string())
    }

    /// The session's working directory, which for an unconfined session is not the root: `/` is
    /// the root and the workspace is the cwd. Both are true and they are different facts.
    fn workspace_path(&self) -> Option<String> {
        Some(self.cwd.to_string_lossy().to_string())
    }

    fn scratch_dir(&self) -> Option<String> {
        self.scratch
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
    }

    /// The directory [`Self::with_session_dirs`] bound as this session's `/tmp` - the one this
    /// backend made 0700 and that [`Self::close`] removes. `None` for a session that was never
    /// given a view of its own, which is a session whose `/tmp` is the box's.
    fn session_tmp(&self) -> Option<String> {
        self.session_tmp
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
    }

    fn secret_env(&self) -> crate::exec::seat::SecretEnv {
        match &self.processes {
            Some(p) => p.secret_env(),
            None => self.secrets.clone(),
        }
    }

    /// The session's own workspace, when `[dotenv] load` is on: the tree whose `.env` the `bash`
    /// tool reads. A backend with no process host still answers here (a fixture asks), and a
    /// read-only one sets nothing, because it cannot have commands.
    fn dotenv_dir(&self) -> Option<std::path::PathBuf> {
        self.dotenv.then(|| self.root.clone())
    }

    fn set_dotenv_env(&self, pairs: Vec<(String, String)>) {
        if let Some(host) = &self.processes {
            host.set_dotenv_env(pairs);
        }
    }

    fn home_path(&self) -> Option<String> {
        let h = self.home.to_string_lossy().to_string();
        (!h.is_empty()).then_some(h)
    }

    /// The session is over, so its `/tmp` goes with it. Best effort and deliberately silent: a
    /// session whose cleanup failed is not a session whose work did not land, and the answer
    /// this returns is the one the operator reads.
    fn close(&self) -> Option<String> {
        if let Some(dir) = &self.session_tmp {
            let _ = std::fs::remove_dir_all(dir);
        }
        None
    }

    fn list(&self, path: &str) -> Result<Vec<DirEntry>, BackendError> {
        let p = self.resolve(path)?;
        self.fenced(&p, false)?;
        let rd = std::fs::read_dir(&p).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => BackendError::NotFound(path.to_string()),
            std::io::ErrorKind::NotADirectory => BackendError::NotADirectory(path.to_string()),
            _ => BackendError::Io(e.to_string()),
        })?;
        let mut out = Vec::new();
        for e in rd.flatten() {
            let meta = e.metadata().ok();
            out.push(DirEntry {
                path: self.display(&e.path()),
                name: e.file_name().to_string_lossy().to_string(),
                is_dir: meta.as_ref().map(|m| m.is_dir()).unwrap_or(false),
                bytes: meta.as_ref().map(|m| m.len()).unwrap_or(0),
                modified: meta.as_ref().and_then(modified_secs),
            });
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(out)
    }

    /// The walk, with a symlinked directory listed but never descended into. `list` reports
    /// a link to a directory as one, so a link back into an ancestor - or a cycle of two links -
    /// queued its target for ever: one search of a small tree never returned.
    fn list_tree(
        &self,
        root: &str,
        limit: usize,
        skip: &dyn Fn(&DirEntry) -> bool,
    ) -> Result<(Vec<DirEntry>, bool), BackendError> {
        if let Some(why) = self.file_refusal(root) {
            return Err(BackendError::Fenced(why));
        }
        let linked = |path: &str| -> bool {
            self.resolve(path)
                .ok()
                .and_then(|p| std::fs::symlink_metadata(&p).ok())
                .is_some_and(|m| m.file_type().is_symlink())
        };
        let mut out = Vec::new();
        let mut queue = std::collections::VecDeque::from([root.to_string()]);
        let mut truncated = false;
        while let Some(dir) = queue.pop_front() {
            let Ok(entries) = self.list(&dir) else {
                continue;
            };
            for e in entries {
                if skip(&e) {
                    continue;
                }
                if out.len() >= limit {
                    // Bounded, and the caller is told it was bounded. A silent cut is the
                    // failure the truncation rule one layer up refuses.
                    truncated = true;
                    return Ok((out, truncated));
                }
                if e.is_dir && !linked(&e.path) {
                    queue.push_back(e.path.clone());
                }
                out.push(e);
            }
        }
        Ok((out, truncated))
    }

    /// A fenced path is absent here as it is absent from the shell's view: `None` and not an
    /// error, because every caller of this asks whether a path exists.
    fn stat(&self, path: &str) -> Option<DirEntry> {
        let p = self.resolve(path).ok()?;
        self.fenced(&p, false).ok()?;
        let meta = std::fs::metadata(&p).ok()?;
        Some(DirEntry {
            path: self.display(&p),
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            is_dir: meta.is_dir(),
            bytes: meta.len(),
            modified: modified_secs(&meta),
        })
    }

    /// Read off the fields rather than asserted: a banner claiming a property the session does
    /// not have is the defect this function exists to avoid, so the exec half comes from
    /// [`crate::exec::Confinement::describe`], measured from inside the boundary itself.
    fn describe(&self) -> String {
        let mode = match (self.writable, self.processes.as_ref()) {
            (_, Some(p)) => {
                let view = match crate::exec::ProcessHost::confinement_summary(p.as_ref()) {
                    Some(c) => c,
                    None => "no confinement seam on this process host, so what a \
                             command can see is unknown — and an unknown boundary is \
                             not a boundary"
                        .to_string(),
                };
                format!("writable + EXEC ({view})")
            }
            (true, None) => "writable".to_string(),
            (false, None) => "read-only".to_string(),
        };
        if self.cwd == self.root {
            format!("host filesystem, {mode}, rooted at {}", self.root.display())
        } else {
            format!(
                "host filesystem, {mode}, rooted at {}; relative paths start at {}",
                self.root.display(),
                self.cwd.display()
            )
        }
    }

    fn processes(&self) -> Option<&dyn crate::exec::ProcessHost> {
        self.processes
            .as_ref()
            .map(|p| p.as_ref() as &dyn crate::exec::ProcessHost)
    }

    fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
        self.processes
            .clone()
            .map(|p| p as std::sync::Arc<dyn crate::exec::ProcessHost>)
    }

    /// The request's `cwd` is relative to where the session sits; the process host wants it
    /// relative to the root. They differ only for a backend rooted at `/`.
    fn workdir(&self, cwd: &str) -> Result<String, BackendError> {
        let dir = self.resolve(cwd)?;
        Ok(dir
            .strip_prefix(&self.root)
            .unwrap_or(&dir)
            .to_string_lossy()
            .into_owned())
    }

    fn interrupt_requested(&self) -> bool {
        self.interrupt.0.as_ref().is_some_and(|p| p())
    }

    fn promote_requested(&self) -> Option<String> {
        // Take, not read: whoever acts on the request (the `bash` wait loop) clears
        // it, so a second pass does not promote the same command twice.
        self.promote
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    fn run_interrupt_requested(&self) -> Option<String> {
        self.run_interrupt
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
}

/// The most symlinks one path may traverse. Linux's own limit is 40 (`ELOOP`
/// above it); matching it means a path this refuses is a path the kernel would
/// have refused too, so no legitimate tree becomes unusable.
const MAX_SYMLINK_HOPS: usize = 40;

/// A `realpath` for a path whose tail may not exist yet: a missing component ends the resolving,
/// a symlink is replaced by its target and resolved in turn, and `..` past the root is a refusal.
/// A leading `~` is the operator's home, read the way a shell reads it - and a ledger key's
/// expansion is this one ([`crate::files::FileLedger::key`]).
pub(crate) fn expand_tilde(path: &str, home: &Path) -> String {
    if home.as_os_str().is_empty() {
        return path.to_string();
    }
    if path == "~" {
        return home.to_string_lossy().to_string();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return format!("{}/{rest}", home.display());
    }
    path.to_string()
}

/// An absolute path, as a remainder under `root`, also when it is spelled through a symlinked
/// ancestor: the root is canonical and the path need not be, so when the plain strip fails the
/// longest existing ancestor is canonicalised and the strip is tried again. `..` ends the attempt.
fn relative_to_root(p: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(r) = p.strip_prefix(root) {
        return Some(r.to_path_buf());
    }
    let mut ancestor = p;
    let mut tail = Vec::new();
    loop {
        if let Ok(real) = ancestor.canonicalize() {
            let full = tail.iter().rev().fold(real, |acc, t| acc.join(t));
            return full.strip_prefix(root).ok().map(Path::to_path_buf);
        }
        tail.push(ancestor.file_name()?.to_os_string());
        ancestor = ancestor.parent()?;
    }
}

fn resolve_under(root: &Path, rel: &Path) -> Option<PathBuf> {
    use std::collections::VecDeque;
    use std::ffi::OsString;

    // The work queue, in order. A symlink target is prepended, which is what makes
    // a chain of links terminate in one loop rather than in recursion.
    let mut queue: VecDeque<OsString> = VecDeque::new();
    for c in rel.components() {
        match c {
            Component::Normal(p) => queue.push_back(p.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => queue.push_back(OsString::from("..")),
            // An absolute or prefixed path inside what should be a relative
            // remainder is not a path this root can contain.
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    let mut out = root.to_path_buf();
    let mut hops = 0usize;
    while let Some(name) = queue.pop_front() {
        if name == ".." {
            if !out.pop() || !out.starts_with(root) {
                return None;
            }
            continue;
        }
        if name == "." {
            continue;
        }
        let cand = out.join(&name);
        // `symlink_metadata` and not `metadata`: the question is whether THIS component is a
        // link, not whether its target exists. A dangling link answers `Ok` here and `Err` to
        // `metadata`, and the dangling one is the one to refuse.
        let Ok(meta) = std::fs::symlink_metadata(&cand) else {
            // Does not exist. Everything left is new; append it literally.
            out = cand;
            for rest in queue {
                if rest == ".." {
                    // A `..` after a non-existent component still has to be
                    // honoured, because the caller may create the parent first.
                    if !out.pop() || !out.starts_with(root) {
                        return None;
                    }
                } else if rest != "." {
                    out.push(rest);
                }
            }
            return out.starts_with(root).then_some(out);
        };
        if !meta.file_type().is_symlink() {
            out = cand;
            continue;
        }
        hops += 1;
        if hops > MAX_SYMLINK_HOPS {
            // A cycle, or a chain long enough that the kernel would refuse it too.
            // A refusal, never a hang and never a partial resolution.
            return None;
        }
        let target = std::fs::read_link(&cand).ok()?;
        // Prepend the target's components so they are resolved in turn. An absolute target
        // restarts the walk at the root and must lie inside it, checked at every step.
        let mut front: VecDeque<OsString> = VecDeque::new();
        if target.is_absolute() {
            let inside = relative_to_root(&target, root)?;
            out = root.to_path_buf();
            for c in inside.components() {
                match c {
                    Component::Normal(p) => front.push_back(p.to_os_string()),
                    Component::CurDir => {}
                    Component::ParentDir => front.push_back(OsString::from("..")),
                    Component::RootDir | Component::Prefix(_) => return None,
                }
            }
        } else {
            for c in target.components() {
                match c {
                    Component::Normal(p) => front.push_back(p.to_os_string()),
                    Component::CurDir => {}
                    Component::ParentDir => front.push_back(OsString::from("..")),
                    Component::RootDir | Component::Prefix(_) => return None,
                }
            }
        }
        while let Some(c) = front.pop_back() {
            queue.push_front(c);
        }
    }
    out.starts_with(root).then_some(out)
}

/// Single-quote one argv element for a shell, the only way that is total: close the quote,
/// escape the quote, reopen. Used by [`ExecBackend::run`], whose contract is argv and whose
/// substrate takes a command string, and by [`crate::runtime::command_of_argv`].
pub(crate) fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/=:,+@".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Recursive listing, over [`ExecBackend::list_tree`]. Written against the trait rather than
/// with `std::fs`, so it works unchanged over a backend whose filesystem is a tar channel, and
/// `limit` bounds the walk. An error, a root that does not exist most often, is an empty walk.
pub fn walk(
    backend: &dyn ExecBackend,
    root: &str,
    limit: usize,
    skip: &dyn Fn(&DirEntry) -> bool,
) -> (Vec<DirEntry>, bool) {
    backend.list_tree(root, limit, skip).unwrap_or_default()
}

/// What a gitignore-aware walk left out: the files under ignored rules, and the first few
/// paths the rules matched, so a miss can say what it did not search.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ignored {
    pub files: usize,
    pub examples: Vec<String>,
}

impl Ignored {
    /// The sentence a search appends, or nothing when the rules dropped no file.
    pub fn note(&self) -> Option<String> {
        if self.files == 0 {
            return None;
        }
        let eg = match self.examples.is_empty() {
            true => String::new(),
            false => format!(
                " (under {})",
                self.examples
                    .iter()
                    .map(|p| format!("`{p}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        Some(format!(
            "{} file(s) ignored by git's ignore rules were not searched{eg}; name one in `path` \
             to search it",
            self.files
        ))
    }
}

/// How many ignored paths [`Ignored::examples`] keeps.
const IGNORED_EXAMPLES: usize = 3;

fn trim_path(p: &str) -> &str {
    let p = p.strip_prefix("./").unwrap_or(p);
    let p = p.trim_end_matches('/');
    if p.is_empty() { "." } else { p }
}

/// The directory holding `path`, `.` for a top-level relative entry.
fn dir_of(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some(("", _)) => "/",
        Some((d, _)) => d,
        None => ".",
    }
}

/// Is `path` a named path or one of its ancestors? Those are walked whatever the rules say:
/// a path the model names is a path it wants searched.
fn on_named_chain(path: &str, named: &[String]) -> bool {
    named
        .iter()
        .any(|n| n == path || (n.starts_with(path) && n.as_bytes().get(path.len()) == Some(&b'/')))
}

/// [`walk`] with git's ignore rules honoured, as ripgrep honours them: `.gitignore` files,
/// `$GIT_DIR/info/exclude` and the global excludes file. Hidden files are still listed, and
/// `named` paths (and their ancestors) bypass the rules and [`default_skip`]. Every rule file is
/// read in one `read_many` after the walk, so a backend over ssh pays one round trip, not one per dir.
///
/// `home` is the operator's home as THIS backend spells paths ([`ExecBackend::home_path`]), where
/// the global excludes file lives; `None` asks for none.
pub fn walk_ignoring(
    backend: &dyn ExecBackend,
    root: &str,
    limit: usize,
    named: &[&str],
    home: Option<&str>,
) -> (Vec<DirEntry>, bool, Ignored) {
    use ignore::gitignore::GitignoreBuilder;

    let named: Vec<String> = named.iter().map(|n| trim_path(n).to_string()).collect();
    let skip = |e: &DirEntry| !on_named_chain(&e.path, &named) && default_skip(e);
    let (entries, truncated) = walk(backend, root, limit, &skip);

    // The root's ancestors hold rules for it too, as git reads them; only for a relative root,
    // whose ancestors are spelled the same way the entries are.
    let root = trim_path(root);
    let mut sources: Vec<String> = Vec::new();
    if root != "." && !root.starts_with('/') && !root.split('/').any(|c| c == "..") {
        let mut d = root;
        loop {
            d = dir_of(d);
            sources.push(match d {
                "." => ".gitignore".to_string(),
                _ => format!("{d}/.gitignore"),
            });
            if d == "." {
                break;
            }
        }
    }
    sources.extend(
        entries
            .iter()
            .filter(|e| !e.is_dir && e.name == ".gitignore")
            .map(|e| e.path.clone()),
    );
    // git's two exclude files are not walk entries: they are read from the paths git derives them
    // from. `.ignore` files are deliberately absent - this walk applies git's rules, not another
    // tool's. Both come after every `.gitignore` in git's precedence order.
    let excluded = exclude_files(backend, root, home);
    if sources.is_empty() && excluded.is_empty() {
        return (entries, truncated, Ignored::default());
    }
    let mut refs: Vec<&str> = sources.iter().map(String::as_str).collect();
    refs.extend(excluded.iter().map(|(path, _)| path.as_str()));
    let read = backend
        .read_many(&refs)
        .unwrap_or_else(|_| refs.iter().map(|p| backend.read(p)).collect());
    let mut rules: HashMap<String, ignore::gitignore::Gitignore> = HashMap::new();
    let mut excludes: Vec<ignore::gitignore::Gitignore> = Vec::new();
    for (path, bytes) in refs.iter().zip(read) {
        let Ok(bytes) = bytes else { continue };
        // A `.gitignore` speaks for its own directory; an exclude file speaks for the directory
        // git roots it at, which is the repository's top and not its `info/` subdirectory.
        let ignore_file = sources.iter().any(|s| s == path);
        let base = match ignore_file {
            true => dir_of(path),
            false => excluded
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, base)| base.as_str())
                .unwrap_or("."),
        };
        let mut b = GitignoreBuilder::new(base);
        for line in String::from_utf8_lossy(&bytes).lines() {
            // A line that does not parse is one rule lost, not the file.
            let _ = b.add_line(None, line);
        }
        if let Ok(gi) = b.build() {
            match ignore_file {
                true => {
                    rules.insert(base.to_string(), gi);
                }
                false => excludes.push(gi),
            }
        }
    }
    if rules.is_empty() && excludes.is_empty() {
        return (entries, truncated, Ignored::default());
    }

    // Walk order puts a directory before its contents, so a pruned parent is known by then.
    let mut pruned: HashSet<String> = HashSet::new();
    let mut ignored = Ignored::default();
    let mut kept = Vec::with_capacity(entries.len());
    for e in entries {
        if on_named_chain(&e.path, &named) {
            kept.push(e);
            continue;
        }
        let parent_pruned = pruned.contains(dir_of(&e.path));
        let drop = parent_pruned || {
            let mut verdict: Option<bool> = None;
            let mut d = e.path.as_str();
            while d != "." && d != "/" {
                d = dir_of(d);
                if let Some(gi) = rules.get(d) {
                    let m = gi.matched(&e.path, e.is_dir);
                    if m.is_ignore() || m.is_whitelist() {
                        verdict = Some(m.is_ignore());
                        break;
                    }
                }
            }
            // Only where no `.gitignore` spoke, and in git's own order: the repository's exclude
            // beats the global one.
            if verdict.is_none() {
                for gi in &excludes {
                    let m = gi.matched(&e.path, e.is_dir);
                    if m.is_ignore() || m.is_whitelist() {
                        verdict = Some(m.is_ignore());
                        break;
                    }
                }
            }
            verdict.unwrap_or(false)
        };
        if !drop {
            kept.push(e);
            continue;
        }
        if !parent_pruned && ignored.examples.len() < IGNORED_EXAMPLES {
            ignored.examples.push(match e.is_dir {
                true => format!("{}/", e.path),
                false => e.path.clone(),
            });
        }
        if e.is_dir {
            pruned.insert(e.path);
        } else {
            ignored.files += 1;
        }
    }
    (kept, truncated, ignored)
}

/// git's two exclude files for the tree under `root`, each with the directory its patterns are
/// relative to: `$GIT_DIR/info/exclude`, then the global excludes file. Found by the paths git
/// derives them from and read through the backend, so a walk over ssh needs no command to ask.
/// A file that cannot be reached - a home outside a remote backend's root, say - is one rule set
/// lost, which is the same stance `.gitignore` parsing takes.
fn exclude_files(
    backend: &dyn ExecBackend,
    root: &str,
    home: Option<&str>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(found) = repo_exclude(backend, root) {
        out.push(found);
    }
    if let Some(path) = global_exclude(backend, home) {
        // A global file applies as though it sat at the top of every repository, so its base is
        // the walk's own root: every entry is under it, and a leading `/` means the root.
        out.push((path, ".".to_string()));
    }
    out
}

/// `$GIT_DIR/info/exclude`, with the repository's top as its base. `.git` is a directory in a
/// normal checkout and a FILE naming one in a linked worktree, which is how letibot's own seats
/// are checked out, so both are read; a worktree's `info/exclude` lives in the COMMON dir.
fn repo_exclude(backend: &dyn ExecBackend, root: &str) -> Option<(String, String)> {
    let mut d = root;
    loop {
        let dot_git = match d {
            "." => ".git".to_string(),
            _ => format!("{d}/.git"),
        };
        if let Some(entry) = backend.stat(&dot_git) {
            let gitdir = match entry.is_dir {
                true => Some(dot_git),
                false => backend
                    .read(&dot_git)
                    .ok()
                    .and_then(|b| gitdir_from(&String::from_utf8_lossy(&b), d)),
            };
            // A `.git` this cannot read is the nearest repository, and one guess further up would
            // be a different repository's rules.
            let gitdir = gitdir?;
            let common = match backend.read(&format!("{gitdir}/commondir")) {
                Ok(bytes) => {
                    let said = String::from_utf8_lossy(&bytes).trim().to_string();
                    match said.is_empty() {
                        true => gitdir,
                        false => join_spelling(&gitdir, &said),
                    }
                }
                Err(_) => gitdir,
            };
            let exclude = format!("{common}/info/exclude");
            return backend.stat(&exclude).map(|_| (exclude, d.to_string()));
        }
        if d == "." || d == "/" {
            return None;
        }
        d = dir_of(d);
    }
}

/// The directory a `.git` FILE names, as the backend spells it: `gitdir: <path>`, whose path is
/// absolute or relative to the directory holding the file.
fn gitdir_from(file: &str, dir: &str) -> Option<String> {
    let rest = file.lines().find_map(|l| l.strip_prefix("gitdir:"))?;
    let said = rest.trim();
    match said.is_empty() {
        true => None,
        false => Some(join_spelling(dir, said)),
    }
}

/// `path` joined with a spelling git wrote, which may be relative or absolute.
fn join_spelling(base: &str, said: &str) -> String {
    match said.starts_with('/') {
        true => said.to_string(),
        false => format!("{base}/{said}"),
    }
}

/// The operator's global excludes file: `core.excludesFile` from git's own config if it sets one,
/// and `$XDG_CONFIG_HOME/git/ignore` (`<home>/.config/git/ignore`) otherwise. `None` when the
/// machine has neither and when no home was named.
fn global_exclude(backend: &dyn ExecBackend, home: Option<&str>) -> Option<String> {
    let home = home.filter(|h| !h.is_empty())?;
    // git reads the XDG config first and `~/.gitconfig` after it, so a later file wins.
    let mut said: Option<String> = None;
    for config in [
        format!("{home}/.config/git/config"),
        format!("{home}/.gitconfig"),
    ] {
        if let Ok(bytes) = backend.read(&config)
            && let Some(v) =
                git_config_value(&String::from_utf8_lossy(&bytes), "core", "excludesfile")
        {
            said = Some(v);
        }
    }
    let path = match said {
        Some(v) if v.starts_with("~/") => format!("{home}/{}", &v[2..]),
        Some(v) => join_spelling(home, &v),
        None => format!("{home}/.config/git/ignore"),
    };
    backend.stat(&path).map(|_| path)
}

/// One `key` of one `[section]` in a git config file, by name and case-insensitively, as git reads
/// them. Enough for `core.excludesFile`: no includes, no `[section "sub"]`, no escapes.
fn git_config_value(file: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in file.lines() {
        let line = line.trim();
        if let Some(head) = line.strip_prefix('[') {
            let name = head.split(']').next().unwrap_or_default().trim();
            inside = name.eq_ignore_ascii_case(section);
            continue;
        }
        if !inside || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case(key) {
            continue;
        }
        // A trailing comment is not part of the value; a quoted value is.
        let v = v.trim();
        let v = match v.strip_prefix('"') {
            Some(rest) => rest.split('"').next().unwrap_or_default(),
            None => v.split(['#', ';']).next().unwrap_or_default().trim(),
        };
        if !v.is_empty() {
            return Some(v.to_string());
        }
    }
    None
}

/// A backend with nothing behind it: the context of a tool run outside any session, which is what
/// `letibot-mcp web` is. Nothing is read, written, listed or run, so a tool that reaches for the
/// disk is refused rather than handed this box's.
pub struct Detached;

impl ExecBackend for Detached {
    fn run(&self, _cmd: &Command) -> Result<Output, BackendError> {
        Err(BackendError::Unsupported("running a command"))
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>, BackendError> {
        Err(BackendError::Unsupported("reading a file"))
    }

    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("writing a file"))
    }

    fn processes_arc(&self) -> Option<Arc<dyn crate::exec::ProcessHost>> {
        None
    }

    fn list(&self, _path: &str) -> Result<Vec<DirEntry>, BackendError> {
        Err(BackendError::Unsupported("listing a directory"))
    }

    fn stat(&self, _path: &str) -> Option<DirEntry> {
        None
    }

    fn describe(&self) -> String {
        "no session: a detached backend".into()
    }
}

/// The default skip set: version-control and build directories, which are never
/// what a question is about and are most of the bytes.
pub fn default_skip(e: &DirEntry) -> bool {
    matches!(
        e.name.as_str(),
        ".git" | "target" | "node_modules" | ".venv" | "__pycache__" | ".cache"
    ) ||
    // On a backend rooted at `/` a walk can reach the kernel's own trees: `/proc` holds files
    // whose size lies and whose reads block, and `/sys`, `/dev` and `/run` are no place a search
    // would find source. Matched on the absolute path, so a project called `dev` is still walked.
    matches!(e.path.as_str(), "/proc" | "/sys" | "/dev" | "/run")
}

#[cfg(test)]
mod tests {

    /// Only the tight seat names a withheld door: a wide seat carries the real one.
    #[test]
    fn only_a_tight_seat_says_it_has_no_secret_door() {
        let note = ("LETIBOT_NO_SECRET_DOOR".to_string(), "tight".to_string());
        assert!(super::seat_env_with_door_note(Vec::new(), true).contains(&note));
        assert!(super::seat_env_with_door_note(Vec::new(), false).is_empty());
    }

    /// The two accessors answer two different questions, and filling a fact named `workspace`
    /// from `root_path()` says `workspace: /` for a seat rooted at the host. The configuration
    /// is right; the accessor answers where the boundary is, not where the session works.
    #[test]
    fn a_seat_rooted_at_the_host_still_reports_its_own_workspace() {
        let dir = std::env::temp_dir()
            .canonicalize()
            .expect("a canonical temp dir");
        // `writable` rather than `executable`: the same root and the same `with_cwd`,
        // and it needs no cgroup to build.
        let b = HostBackend::writable("/")
            .expect("a whole-host backend")
            .with_cwd(&dir)
            .expect("the session's workspace");
        assert_eq!(b.root_path().as_deref(), Some("/"), "the root is the host");
        assert_eq!(
            b.workspace_path().as_deref(),
            Some(dir.to_string_lossy().as_ref()),
            "and the workspace is where the session works"
        );
        // The property the second question exists for: a relative path starts here,
        // not at `/`.
        assert_eq!(b.cwd(), dir.as_path());
        // A confined seat has the two equal, which is why this hid. With
        // `root == workspace` the two accessors agree, so the wrong one looks right.
        let c = HostBackend::new(&dir).expect("a project-rooted backend");
        assert_eq!(c.root_path(), c.workspace_path());
    }
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A backend whose files are here answers this box's memory: the seam exists for the
    /// placement, and its default must not change a session that was never placed.
    #[test]
    fn a_local_backend_answers_this_box() {
        let d = tempdir::TempDir::new();
        let b = HostBackend::new(d.path()).expect("a project-rooted backend");
        // Free memory moves between two reads; the machine and its size do not.
        let crate::exec::memory::Machine::Here(Some(got)) = b.machine_memory() else {
            panic!("a local backend answers this box: {:?}", b.machine_memory());
        };
        let here = crate::exec::memory::Meminfo::read().expect("this box has /proc/meminfo");
        assert_eq!(got.total, here.total);
        assert_eq!(b.host_label(), None, "there is no other machine to name");
    }

    fn fixture() -> (tempdir::TempDir, HostBackend) {
        let d = tempdir::TempDir::new();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(d.path().join("src/lib.rs"), "fn main() {}\n").unwrap();
        std::fs::write(d.path().join("README.md"), "hello\n").unwrap();
        let b = HostBackend::new(d.path()).unwrap();
        (d, b)
    }

    /// Nested rules apply below their own directory, a `!` re-includes, an ancestor's rules
    /// reach a walk rooted below it, and a named path is walked whatever the rules say.
    #[test]
    fn walk_ignoring_applies_nested_rules_and_bypasses_named_paths() {
        let d = tempdir::TempDir::new();
        for (p, body) in [
            (".gitignore", "*.tmp\n!keep.tmp\nout/\n"),
            ("a/.gitignore", "local.rs\n"),
            ("a/local.rs", ""),
            ("a/x.rs", ""),
            ("a/b.tmp", ""),
            ("a/keep.tmp", ""),
            ("out/z.rs", ""),
            ("target/t.rs", ""),
        ] {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, body).unwrap();
        }
        let b = HostBackend::new(d.path()).unwrap();
        let files = |r: &(Vec<DirEntry>, bool, Ignored)| -> Vec<String> {
            r.0.iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.path.clone())
                .collect()
        };

        let r = walk_ignoring(&b, ".", 1000, &["."], None);
        let got = files(&r);
        assert!(got.contains(&"a/x.rs".to_string()), "{got:?}");
        assert!(got.contains(&"a/keep.tmp".to_string()), "{got:?}");
        for gone in ["a/local.rs", "a/b.tmp", "out/z.rs", "target/t.rs"] {
            assert!(!got.contains(&gone.to_string()), "{gone} in {got:?}");
        }
        assert_eq!(r.2.files, 3, "{:?}", r.2);

        // Rooted at `a`, the root's `.gitignore` still drops `b.tmp`.
        let got = files(&walk_ignoring(&b, "a", 1000, &["a"], None));
        assert!(!got.contains(&"a/b.tmp".to_string()), "{got:?}");

        // Named, an ignored directory and a default-skipped one are walked.
        let got = files(&walk_ignoring(&b, ".", 1000, &["out", "target/t.rs"], None));
        assert!(got.contains(&"out/z.rs".to_string()), "{got:?}");
        assert!(got.contains(&"target/t.rs".to_string()), "{got:?}");
    }

    /// git's two exclude files are read as git reads them, from the paths git derives them from:
    /// the repository's `info/exclude` and the operator's global excludes file, which is spelled
    /// inside the tree here because that is the only place a backend rooted here can reach. A named
    /// path still bypasses them, as it bypasses a `.gitignore`.
    #[test]
    fn the_exclude_files_are_read_and_a_named_path_still_bypasses_them() {
        let d = tempdir::TempDir::new();
        for (p, body) in [
            // A worktree's `.git` is a DIRECTORY here; the linked-worktree shape is the same
            // question asked of a file that names the git dir, and this tree's own checkout is one.
            (".git/info/exclude", "*.skipme\n"),
            (".gitignore", "*.tmp\n"),
            // `~/.config/git/ignore` is git's default global excludes file, reached through the
            // home the walk is told about.
            (".home/.config/git/ignore", "*.gen\n"),
            (
                ".home/.gitconfig",
                "[core]\n\texcludesFile = ~/.config/git/ignore\n",
            ),
            ("a.txt", ""),
            ("nested/a.txt", ""),
            ("a.skipme", ""),
            ("a.tmp", ""),
            ("a.gen", ""),
            ("nested/b.gen", ""),
        ] {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, body).unwrap();
        }
        let b = HostBackend::new(d.path()).unwrap();
        let names = |r: &(Vec<DirEntry>, bool, Ignored)| -> Vec<String> {
            r.0.iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.path.clone())
                .collect()
        };

        let r = walk_ignoring(&b, ".", 1000, &["."], Some(".home"));
        let got = names(&r);
        assert!(got.contains(&"a.txt".to_string()), "{got:?}");
        for gone in ["a.skipme", "a.tmp", "a.gen", "nested/b.gen"] {
            assert!(
                !got.contains(&gone.to_string()),
                "{gone} survived in {got:?}"
            );
        }
        // The count and the sentence are the tool's whole answer about what it did not search.
        assert_eq!(r.2.files, 4, "{:?}", r.2);
        assert!(
            r.2.note()
                .unwrap_or_default()
                .contains("git's ignore rules"),
            "{:?}",
            r.2
        );

        // Naming a path is asking for it: the walk reaches it whatever the rules say.
        let got = names(&walk_ignoring(
            &b,
            ".",
            1000,
            &["a.skipme", "a.gen"],
            Some(".home"),
        ));
        assert!(got.contains(&"a.skipme".to_string()), "{got:?}");
        assert!(got.contains(&"a.gen".to_string()), "{got:?}");
        assert!(!got.contains(&"a.tmp".to_string()), "{got:?}");

        // With no home named, the repository's exclude still applies and the global one is simply
        // not read: a rule set the walk cannot reach is one rule set lost, not a changed answer.
        let got = names(&walk_ignoring(&b, ".", 1000, &["."], None));
        assert!(got.contains(&"a.gen".to_string()), "{got:?}");
        assert!(!got.contains(&"a.skipme".to_string()), "{got:?}");
    }

    /// A backend rooted at `/` with the workspace as its cwd: a relative path is the
    /// workspace's, an absolute one is the host's, and what is shown back is relative to the
    /// workspace when under it and absolute otherwise.
    #[test]
    fn relative_paths_start_at_the_cwd_not_the_root() {
        let d = tempdir::TempDir::new();
        std::fs::create_dir_all(d.path().join("ws/src")).unwrap();
        std::fs::write(d.path().join("ws/src/lib.rs"), "fn main() {}\n").unwrap();
        std::fs::write(d.path().join("outside.txt"), "x\n").unwrap();
        let ws = d.path().join("ws").canonicalize().unwrap();
        let b = HostBackend::new("/").unwrap().with_cwd(&ws).unwrap();
        assert_eq!(b.cwd(), ws.as_path());
        assert_eq!(b.read("src/lib.rs").unwrap(), b"fn main() {}\n");
        assert_eq!(b.read("./src/lib.rs").unwrap(), b"fn main() {}\n");
        assert_eq!(
            b.read(&ws.join("src/lib.rs").to_string_lossy()).unwrap(),
            b"fn main() {}\n"
        );
        // Absolute paths outside the workspace are still the host's, this is a `/` root.
        assert_eq!(
            b.read(&d.path().join("outside.txt").to_string_lossy())
                .unwrap(),
            b"x\n"
        );
        // Shown back: relative under the workspace, absolute elsewhere.
        assert_eq!(b.display(&ws.join("src/lib.rs")), "src/lib.rs");
        let outside = d.path().canonicalize().unwrap().join("outside.txt");
        assert_eq!(b.display(&outside), outside.to_string_lossy());
        // A command's `.` is the workspace, root-relative for the process host.
        let wd = b.workdir(".").unwrap();
        assert_eq!(Path::new("/").join(&wd), ws);
        assert!(!wd.starts_with('/'), "root-relative, got {wd}");
        // The pseudo-filesystems are skipped by the default walk on such a root.
        for p in ["/proc", "/sys", "/dev", "/run"] {
            let e = DirEntry {
                path: p.into(),
                name: p[1..].into(),
                is_dir: true,
                bytes: 0,
                modified: None,
            };
            assert!(default_skip(&e), "{p} must be skipped");
        }
        let e = DirEntry {
            path: "src/dev".into(),
            name: "dev".into(),
            is_dir: true,
            bytes: 0,
            modified: None,
        };
        assert!(
            !default_skip(&e),
            "a project directory called dev is walked"
        );
        // A cwd outside the root is refused.
        let confined = HostBackend::new(&ws).unwrap();
        assert!(confined.with_cwd(d.path()).is_err());
    }

    #[test]
    fn reads_within_the_root_and_refuses_outside_it() {
        let (_d, b) = fixture();
        assert_eq!(b.read("src/lib.rs").unwrap(), b"fn main() {}\n");
        for escape in ["../../etc/passwd", "/etc/passwd", "src/../../../etc/passwd"] {
            assert!(
                matches!(b.read(escape), Err(BackendError::Outside(_))),
                "{escape} must not resolve"
            );
        }
    }

    /// A leading `~` expands to the backend's home, the way opencode's
    /// `os.homedir()` does - not to a literal directory named `~` under the root.
    #[test]
    fn a_leading_tilde_expands_to_the_backends_home() {
        let d = tempdir::TempDir::new();
        std::fs::create_dir_all(d.path().join("sub")).unwrap();
        std::fs::write(d.path().join("sub/f.txt"), "tilta\n").unwrap();
        // Root at `/` so the home (under the temp dir) is reachable, and pin the
        // home to prove `~` means *it* and not a literal `~` directory.
        let b = HostBackend::new("/")
            .unwrap()
            .with_home(d.path().to_path_buf());

        let p = b.resolve("~/sub/f.txt").unwrap();
        // Canonical, because the walk from `/` follows every link on the way - on macOS
        // the temp dir is under `/var`, which is `/private/var`.
        assert_eq!(p, d.path().canonicalize().unwrap().join("sub/f.txt"));
        assert_eq!(b.read("~/sub/f.txt").unwrap(), b"tilta\n");
        // `~` alone is the home itself.
        assert_eq!(b.resolve("~").unwrap(), d.path().canonicalize().unwrap());
    }

    /// The promote channel the daemon wires from the hub is read and cleared by
    /// the `bash` wait loop, so a head's Ctrl+B is honoured once.
    #[test]
    fn a_promote_request_is_taken_not_merely_read() {
        let (_d, b) = fixture();
        let channel = Arc::new(std::sync::Mutex::new(None));
        let b = b.with_promote_channel(channel.clone());
        assert_eq!(b.promote_requested(), None);
        *channel.lock().unwrap() = Some("dead".to_string());
        assert_eq!(b.promote_requested().as_deref(), Some("dead"));
        // Taken: the second read sees nothing, so the command is not promoted twice.
        assert_eq!(b.promote_requested(), None);
    }

    #[test]
    fn a_missing_path_is_its_own_error_because_clause_one_hangs_off_it() {
        let (_d, b) = fixture();
        assert!(matches!(
            b.read("src/nope.rs"),
            Err(BackendError::NotFound(_))
        ));
    }

    #[test]
    fn write_and_run_are_named_and_refused_rather_than_missing() {
        let (_d, b) = fixture();
        let e = b.write("a", b"x").unwrap_err();
        assert!(format!("{e}").contains("read-only"), "{e}");
        let e = b
            .run(&Command {
                argv: vec!["ls".into()],
                cwd: ".".into(),
                env: vec![],
            })
            .unwrap_err();
        assert!(format!("{e}").contains("cannot start processes"), "{e}");
        // The model reads this: a Rust type name or a document section is not a name it can act on.
        for internal in ["HostBackend", "§", "11.4"] {
            assert!(!format!("{e}").contains(internal), "{e}");
        }
    }

    /// A containment escape the namespaces do NOT make moot: `canonicalize` fails on a path that
    /// does not exist, so a check that skips it is no check. Read, write, edit, glob and grep are
    /// in-process calls on the daemon's own namespace, which confines the exec path only.
    #[test]
    fn a_new_file_under_a_symlinked_out_parent_is_refused() {
        let d = tempdir::TempDir::new();
        let outside = d.path().join("outside");
        let root = d.path().join("root");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::create_dir_all(&root).expect("root");
        // The escape: a link inside the root pointing at a directory outside it.
        std::os::unix::fs::symlink(&outside, root.join("escape")).expect("symlink");
        let b = HostBackend::writable(&root).expect("writable");

        // The path that DOES exist was always refused, and still is.
        assert!(matches!(b.resolve("escape"), Err(BackendError::Outside(_))));
        // The path that does not exist yet is the hole.
        let e = b.resolve("escape/new.txt");
        assert!(
            matches!(e, Err(BackendError::Outside(_))),
            "a new file under a symlinked-out parent must be refused, got {e:?}"
        );
        // And through `write`, which is where the damage would land. Guard the fact,
        // not the proxy: the assertion is that nothing appeared on the operator's
        // disk outside the root, not merely that the call returned an error.
        let _ = b.write("escape/new.txt", b"escaped");
        assert!(
            !outside.join("new.txt").exists(),
            "a write escaped the root to {}",
            outside.join("new.txt").display()
        );
        // A deeper tail, so the fix cannot be "check one level".
        let _ = b.write("escape/a/b/c.txt", b"escaped");
        assert!(!outside.join("a").exists(), "a deep write escaped the root");
    }

    /// A link spelled through a symlinked ancestor is still inside: the root is canonical and
    /// the link's target need not be, so the fixture builds the ancestor explicitly to mean the
    /// same on a box whose temp dir is canonical.
    #[test]
    fn an_absolute_link_through_a_symlinked_ancestor_stays_inside() {
        let d = tempdir::TempDir::new();
        let real = d.path().join("real-ws");
        std::fs::create_dir_all(real.join("src")).expect("src");
        std::os::unix::fs::symlink(&real, d.path().join("alias")).expect("alias");
        // The link names its target through the alias, not through the root's spelling.
        std::os::unix::fs::symlink(d.path().join("alias/src"), real.join("via")).expect("via");
        let b = HostBackend::writable(&real).expect("writable");
        let p = b
            .resolve("via/x.txt")
            .expect("a link through an alias of the root resolves");
        assert_eq!(p, real.canonicalize().unwrap().join("src/x.txt"));
        // And an absolute path the model spells through the alias is the same file.
        let q = b
            .resolve(&d.path().join("alias/src/y.txt").display().to_string())
            .expect("an absolute path through the alias resolves");
        assert_eq!(q, real.canonicalize().unwrap().join("src/y.txt"));
        // Still a refusal for a target that really is outside.
        std::os::unix::fs::symlink(d.path(), real.join("up")).expect("up");
        assert!(matches!(b.resolve("up/x"), Err(BackendError::Outside(_))));
    }

    #[test]
    fn a_symlink_that_stays_inside_the_root_still_works() {
        // The other direction, because a containment fix that refuses everything
        // looks exactly like one that works. A project with an internal symlink is
        // ordinary, and `resolve` must follow it.
        let d = tempdir::TempDir::new();
        let root = d.path().join("root");
        std::fs::create_dir_all(root.join("real")).expect("real");
        // Canonical, so the `starts_with` checks below compare like with like (macOS: `/var`
        // is `/private/var`). The links are still made under it, absolute and relative.
        let root = root.canonicalize().expect("root");
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).expect("symlink");
        let b = HostBackend::writable(&root).expect("writable");
        let p = b
            .resolve("link/new.txt")
            .expect("an internal link resolves");
        assert!(p.starts_with(&root), "{}", p.display());
        b.write("link/new.txt", b"inside")
            .expect("write through an internal link");
        assert_eq!(
            std::fs::read_to_string(root.join("real/new.txt")).unwrap_or_default(),
            "inside"
        );
        // A relative link, and a link whose target is itself a link.
        std::os::unix::fs::symlink("real", root.join("rel")).expect("relative symlink");
        std::os::unix::fs::symlink("link", root.join("link2")).expect("link to a link");
        assert!(b.resolve("rel/x.txt").expect("relative").starts_with(&root));
        assert!(
            b.resolve("link2/x.txt")
                .expect("chained")
                .starts_with(&root)
        );
    }

    #[test]
    fn a_symlink_loop_is_a_refusal_and_not_a_hang() {
        // The cost of resolving component by component is that a cycle is now this
        // function's problem. It is bounded, and the bound is a refusal.
        let d = tempdir::TempDir::new();
        let root = d.path().join("root");
        std::fs::create_dir_all(&root).expect("root");
        std::os::unix::fs::symlink("b", root.join("a")).expect("a->b");
        std::os::unix::fs::symlink("a", root.join("b")).expect("b->a");
        let b = HostBackend::writable(&root).expect("writable");
        let e = b.resolve("a/x.txt");
        assert!(matches!(e, Err(BackendError::Outside(_))), "{e:?}");
    }

    #[test]
    fn walk_is_bounded_and_says_so() {
        let (_d, b) = fixture();
        let (all, truncated) = walk(&b, ".", 100, &default_skip);
        assert!(all.iter().any(|e| e.path == "src/lib.rs"));
        assert!(!truncated);
        let (few, truncated) = walk(&b, ".", 1, &default_skip);
        assert_eq!(few.len(), 1);
        assert!(truncated);
    }

    /// The tree the two walk paths have to agree on: a directory, a name with a space in it, a
    /// nested file, and a `target/` that [`default_skip`] must drop before descending into it.
    const TREE: &[(&str, &str, bool, u64)] = &[
        ("/w", "a b", true, 0),
        ("/w", "empty", true, 0),
        ("/w", "plain.txt", false, 12),
        ("/w", "target", true, 0),
        ("/w/a b", "inner.txt", false, 7),
        ("/w/target", "junk", false, 999),
    ];

    fn kids_of(entries: &[(&str, &str, bool, u64)]) -> HashMap<String, Vec<DirEntry>> {
        let mut kids: HashMap<String, Vec<DirEntry>> = HashMap::new();
        for (parent, name, is_dir, bytes) in entries {
            kids.entry((*parent).to_string())
                .or_default()
                .push(DirEntry {
                    path: format!("{parent}/{name}"),
                    name: (*name).to_string(),
                    is_dir: *is_dir,
                    bytes: *bytes,
                    modified: None,
                });
        }
        // Firecode's `list` sorts by name, and the loop's order is what an override
        // has to reproduce, so the fake sorts the same way.
        for v in kids.values_mut() {
            v.sort_by(|a, b| a.name.cmp(&b.name));
        }
        kids
    }

    fn paths(entries: &[DirEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.path.as_str()).collect()
    }

    /// A backend that is the tree in memory, with no `list_tree` of its own: the
    /// trait's default drives it one directory at a time, and the count of `list`
    /// calls is what says so.
    struct TreeFake {
        kids: HashMap<String, Vec<DirEntry>>,
        list_calls: AtomicUsize,
    }

    impl ExecBackend for TreeFake {
        fn run(&self, _cmd: &Command) -> Result<Output, BackendError> {
            Err(BackendError::Unsupported("a fake runs nothing"))
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
            Err(BackendError::NotFound(path.to_string()))
        }
        fn write(&self, path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
            Err(BackendError::NotFound(path.to_string()))
        }
        fn list(&self, path: &str) -> Result<Vec<DirEntry>, BackendError> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            // A directory the tree does not mention is empty, not an error: an empty
            // directory is a real directory and the loop must call `list` for it.
            Ok(self.kids.get(path).cloned().unwrap_or_default())
        }
        fn stat(&self, _path: &str) -> Option<DirEntry> {
            None
        }
        fn describe(&self) -> String {
            "a tree in memory".into()
        }
        fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
            None
        }
    }

    /// The same shape with `list_tree` defined, as firecode defines it. An
    /// override that quietly fell back on the loop would still return entries, so the
    /// counts are the assertion and the entries alone are not.
    struct OneCallFake {
        tree_calls: AtomicUsize,
        list_calls: AtomicUsize,
    }

    impl ExecBackend for OneCallFake {
        fn run(&self, _cmd: &Command) -> Result<Output, BackendError> {
            Err(BackendError::Unsupported("a fake runs nothing"))
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
            Err(BackendError::NotFound(path.to_string()))
        }
        fn write(&self, path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
            Err(BackendError::NotFound(path.to_string()))
        }
        fn list(&self, _path: &str) -> Result<Vec<DirEntry>, BackendError> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }
        fn stat(&self, _path: &str) -> Option<DirEntry> {
            None
        }
        fn describe(&self) -> String {
            "a tree in memory, in one command".into()
        }
        fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
            None
        }
        fn list_tree(
            &self,
            root: &str,
            _limit: usize,
            _skip: &dyn Fn(&DirEntry) -> bool,
        ) -> Result<(Vec<DirEntry>, bool), BackendError> {
            self.tree_calls.fetch_add(1, Ordering::SeqCst);
            Ok((
                vec![DirEntry {
                    path: format!("{root}/one"),
                    name: "one".into(),
                    is_dir: false,
                    bytes: 1,
                    modified: None,
                }],
                false,
            ))
        }
    }

    /// The seam's cost, counted: a backend whose `list_tree` is defined is asked once for the
    /// whole tree and never per directory.
    #[test]
    fn a_defined_list_tree_is_one_call_and_never_the_loop() {
        let b = OneCallFake {
            tree_calls: AtomicUsize::new(0),
            list_calls: AtomicUsize::new(0),
        };
        let (got, truncated) = walk(&b, "/w", 100, &default_skip);
        assert_eq!(
            paths(&got),
            vec!["/w/one"],
            "the override's answer comes back"
        );
        assert!(!truncated);
        assert_eq!(b.tree_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            b.list_calls.load(Ordering::SeqCst),
            0,
            "the override fell back to the per-directory loop"
        );
    }

    /// The default is still the loop, one call per directory, in its own order - and
    /// none at all for a directory `skip` removed before descent.
    #[test]
    fn the_default_list_tree_is_the_per_directory_loop() {
        let b = TreeFake {
            kids: kids_of(TREE),
            list_calls: AtomicUsize::new(0),
        };
        let (got, truncated) = walk(&b, "/w", 100, &default_skip);
        assert_eq!(
            paths(&got),
            vec!["/w/a b", "/w/empty", "/w/plain.txt", "/w/a b/inner.txt"],
            "breadth-first, siblings by name, skipped directories not descended"
        );
        assert!(!truncated);
        assert_eq!(
            b.list_calls.load(Ordering::SeqCst),
            3,
            "one call per directory: /w, /w/a b, /w/empty — and none for the skipped target"
        );
    }

    /// `find`'s listing and the loop's answer are the same list, entry for entry and in the same
    /// order, which is the whole contract an override has to keep. The listing is written the way
    /// `find` prints it, depth-first, with a name containing a space and a directory entry.
    #[test]
    fn the_find_listing_parses_byte_identically_to_the_loop() {
        let b = TreeFake {
            kids: kids_of(TREE),
            list_calls: AtomicUsize::new(0),
        };
        let listing: &[u8] = b"d\t0\t/w/a b\n\
                              f\t7\t/w/a b/inner.txt\n\
                              d\t0\t/w/empty\n\
                              f\t12\t/w/plain.txt\n\
                              d\t0\t/w/target\n\
                              f\t999\t/w/target/junk\n";
        let (looped, cut_loop) = walk(&b, "/w", 100, &default_skip);
        let (found, cut_find) =
            crate::firecode::tree_in_walk_order(listing, "/w", 100, &default_skip);
        assert_eq!(
            found, looped,
            "the one-command listing and the loop disagree"
        );
        assert_eq!(cut_find, cut_loop);
        // And the bound cuts both in the same place, saying so the same way.
        let (few_loop, cut_loop) = walk(&b, "/w", 2, &default_skip);
        let (few_find, cut_find) =
            crate::firecode::tree_in_walk_order(listing, "/w", 2, &default_skip);
        assert_eq!(few_find, few_loop);
        assert_eq!((cut_find, cut_loop), (true, true));
        assert_eq!(paths(&few_find), vec!["/w/a b", "/w/empty"]);
    }

    /// A backend whose `read` is counted and whose `read_many` is the default: the
    /// shape of every backend that has not said its `read` is a round trip.
    struct PerFileReads {
        read_calls: AtomicUsize,
    }

    impl ExecBackend for PerFileReads {
        fn run(&self, _cmd: &Command) -> Result<Output, BackendError> {
            Err(BackendError::Unsupported("a fake runs nothing"))
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
            self.read_calls.fetch_add(1, Ordering::SeqCst);
            if path.ends_with("gone") {
                return Err(BackendError::NotFound(path.to_string()));
            }
            Ok(format!("body of {path}").into_bytes())
        }
        fn write(&self, path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
            Err(BackendError::NotFound(path.to_string()))
        }
        fn list(&self, _path: &str) -> Result<Vec<DirEntry>, BackendError> {
            Ok(Vec::new())
        }
        fn stat(&self, _path: &str) -> Option<DirEntry> {
            None
        }
        fn describe(&self) -> String {
            "reads one file at a time".into()
        }
        fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
            None
        }
    }

    /// The default `read_many` is the per-file loop, one `read` per path and the same answers in
    /// the same order, which is what makes this seam safe to add under `grep`.
    #[test]
    fn the_default_read_many_is_the_per_file_loop() {
        let b = PerFileReads {
            read_calls: AtomicUsize::new(0),
        };
        let got = b
            .read_many(&["/w/a", "/w/gone", "/w/b"])
            .expect("the default cannot fail as a whole");
        assert_eq!(
            b.read_calls.load(Ordering::SeqCst),
            3,
            "one read per path: {got:?}"
        );
        assert_eq!(got[0].as_ref().unwrap(), b"body of /w/a");
        assert!(
            matches!(got[1].as_ref(), Err(BackendError::NotFound(_))),
            "a path that cannot be read is that SLOT's answer, not the call's"
        );
        assert_eq!(got[2].as_ref().unwrap(), b"body of /w/b");
        // And nothing is asked of the backend for nothing.
        assert_eq!(b.read_many(&[]).expect("an empty page").len(), 0);
        assert_eq!(b.read_calls.load(Ordering::SeqCst), 3);
    }

    /// A named pipe in a tree is not a file a search may open: a `read` of it blocks until a writer
    /// appears. The refusal is the bound, and the assertion is a timeout because the failure this
    /// guards against is a hang.
    #[test]
    fn a_named_pipe_in_the_tree_is_refused_and_not_read_forever() {
        let d = tempdir::TempDir::new();
        let pipe = d.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !made {
            // `mkfifo` is not on this box; a skip said out loud rather than a green that measured
            // nothing.
            eprintln!("a_named_pipe_in_the_tree_is_refused_and_not_read_forever: no mkfifo here");
            return;
        }
        let b = HostBackend::new(d.path()).expect("a project-rooted backend");
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let got = b.read("pipe");
            let _ = tx.send(format!("{got:?}"));
        });
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(said) => assert!(
                said.contains("regular file"),
                "a pipe was read rather than refused: {said}"
            ),
            Err(_) => panic!(
                "reading a named pipe with no writer blocked, which no deadline in this process \
                 can end"
            ),
        }
        let _ = reader.join();
    }
}

/// A tiny temp-directory helper for this crate's tests: the workspace has no `tempfile`
/// dependency. `pub` because the built-ins' tests need the same fixture.
#[cfg(any(test, feature = "testing"))]
pub mod tempdir {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static N: AtomicU64 = AtomicU64::new(0);

    pub struct TempDir(PathBuf);

    impl TempDir {
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            let n = N.fetch_add(1, Ordering::Relaxed);
            // Two things a fixture directory must be, and neither is free:
            //
            // SHORT, because a test that binds a unix socket under it has `sun_path` (104 bytes on a
            // Mac) to fit in, and a Mac's `$TMPDIR` is a long `/var/folders/...`; and CANONICAL,
            // because `$TMPDIR` there is a symlink (`/tmp` is `/private/tmp`), so a product that
            // canonicalises a path and a fixture that does not would disagree about one directory.
            let root = std::path::Path::new("/tmp");
            let root = match root.is_dir() {
                true => root.to_path_buf(),
                false => std::env::temp_dir(),
            };
            let root = root.canonicalize().unwrap_or(root);
            let p = root.join(format!("lb-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&p).expect("temp dir");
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
