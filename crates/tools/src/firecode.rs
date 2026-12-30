//! The firecode backend: a subagent's tools run inside a VM while the model stays on the host.
//! The VM is the boundary, so a session placed here runs at allow-all; files are the guest's,
//! a job is the `firecode in` client, and the child works on a copy of the one repository.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use crate::backend::{BackendError, Command, DirEntry, ExecBackend, Output};
use crate::exec::{Boundary, ConfinePlan, Confinement, ExecError, HostProcesses};

pub mod boot;
pub mod cli;
pub mod held;
pub mod keep;
pub mod taps;

/// Where the `firecode` CLI is. `$FIRECODE_BIN`, else `firecode` on `PATH`.
pub fn firecode_bin() -> PathBuf {
    std::env::var_os("FIRECODE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("firecode"))
}

/// Whether this host can place a session in a firecode VM at all: the CLI that [`firecode_bin`]
/// names, found. `Err` says what was looked for and where. Asked before a child is spawned, so a
/// box without it is a refusal at the call the model can act on.
pub fn firecode_available() -> Result<PathBuf, String> {
    firecode_available_at(firecode_bin())
}

/// [`firecode_available`] for a CLI the caller names, rather than the one `$FIRECODE_BIN` names.
/// A seam a test uses so it never has to set that variable, which every other test in the binary
/// would read at the same moment.
pub fn firecode_available_at(bin: PathBuf) -> Result<PathBuf, String> {
    let runnable = |p: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if bin.components().count() > 1 {
        return if runnable(&bin) {
            Ok(bin)
        } else {
            Err(format!(
                "$FIRECODE_BIN names {}, which is not a program here",
                bin.display()
            ))
        };
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|d| d.join(&bin))
        .find(|p| runnable(p))
        .ok_or_else(|| "there is no `firecode` on this host's PATH (nor $FIRECODE_BIN)".to_string())
}

/// The firecode this host would place a subagent with: where it is, and whether it can
/// give a copy its source's layers. The daemon asks once at start and says it in the banner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub path: PathBuf,
    pub inherit: bool,
}

/// [`firecode_available`] and [`probe`] together, or `None` when there is no firecode.
pub fn installed() -> Option<Installed> {
    let path = firecode_available().ok()?;
    let inherit = probe(&path).inherit;
    Some(Installed { path, inherit })
}

/// One VM this process holds: what a close needs to find it from a thread that does not hold the
/// session's harness - the client, the copy, the run whose copy-out record says where the work went,
/// and whether the copy is somebody's own mounted folder (which is never removed).
#[derive(Debug, Clone)]
struct Live {
    session: String,
    bin: PathBuf,
    project: PathBuf,
    run: String,
    mounted: bool,
}

/// The VMs this process's live backends hold. A backend registers when its VM is up and leaves when
/// it is brought down.
static LIVE: std::sync::Mutex<Vec<Live>> = std::sync::Mutex::new(Vec::new());

/// Bring down every VM a live backend in this process still holds, the daemon's last act: a
/// subagent's backend lives on a thread `process::exit` does not unwind, so its `Drop` never runs.
/// All at once, because four `down`s in a row outlast a forced stop's five-second grace.
pub fn down_all() {
    let live = std::mem::take(&mut *LIVE.lock().unwrap_or_else(|e| e.into_inner()));
    let downs: Vec<_> = live
        .into_iter()
        .map(|vm| {
            std::thread::spawn(move || {
                // Bounded: this runs at the daemon's last act, and a `down` whose client never
                // answers would hold the stop for ever - which is the whole reason they are run
                // at once.
                let _ = crate::rpc::run_bounded(
                    &vm.bin,
                    &[
                        "down".to_string(),
                        "--project".to_string(),
                        vm.project.display().to_string(),
                    ],
                    CLIENT_TIMEOUT,
                );
            })
        })
        .collect();
    for d in downs {
        let _ = d.join();
    }
}

/// Whether a VM this process booted for `session` is still up.
pub fn held_for(session: &str) -> bool {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|vm| vm.session == session)
}

/// Bring down the VM this process booted for `session`, from any thread, and wait for its copy-out
/// the way the backend's own `down` does. `false` when nothing here holds one for that session, so a
/// caller can tell the two silences apart and does not claim a VM it never had.
pub fn down_session(session: &str) -> bool {
    let held = LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|vm| vm.session == session)
        .cloned();
    let Some(vm) = held else {
        return false;
    };
    // The backend's own `down`, over a record of that VM: one body, so the copy-out wait and the
    // copy's removal cannot differ between a close that reached the worker and one that did not.
    FirecodeBackend::from_record(vm).down();
    true
}

/// What the installed firecode can do, asked once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// `layer inherit`: a copy boots with its source's layers.
    pub inherit: bool,
    /// `gc --run`: a run directory can be retired by firecode itself (`docs/lifecycle.md` d.5).
    pub gc_run: bool,
    /// `gc --state`: a per-project state layer can be retired by firecode itself.
    pub gc_state: bool,
    /// `--ephemeral` on `up`: the state goes once the copy-out is published. Newer than this
    /// tree, so an older CLI is the normal case and the environment variable below is ignored.
    pub ephemeral: bool,
}

/// How long one `--help` gets when a capability is probed, and why it is short: a usage line is
/// local work, so a help that has not answered has nothing to say and the caller's fallback is
/// better than a boot waiting on it.
const PROBE_BOUND: Duration = Duration::from_secs(5);

/// Ask `bin` what it can do. The verbs are read off its own usage lines, which name every
/// subcommand and flag it has - no version number to keep in step with.
pub fn probe(bin: &Path) -> Probe {
    let help = |args: &[&str]| -> String {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        // Bounded ([`PROBE_BOUND`]): a client call asked once at start, and the banner it feeds
        // must not be what holds a daemon's startup. Shorter than [`CLIENT_TIMEOUT`] because a
        // `--help` that has not answered in five seconds has nothing to say.
        match crate::rpc::run_bounded(bin, &args, PROBE_BOUND) {
            crate::rpc::Ended::Answered(o) => {
                let mut t = String::from_utf8_lossy(&o.stdout).into_owned();
                t.push_str(&String::from_utf8_lossy(&o.stderr));
                t
            }
            _ => String::new(),
        }
    };
    let layer = help(&["layer", "--help"]);
    let gc = help(&["gc", "--help"]);
    let up = help(&["up", "--help"]);
    Probe {
        inherit: layer.contains("inherit"),
        // A `gc` this firecode does not have answers with its top-level usage, which names no
        // `--run`: the same answer as a `gc` that has neither flag, and the reap falls back.
        gc_run: gc.contains("--run"),
        gc_state: gc.contains("--state"),
        ephemeral: up.contains("ephemeral") || help(&["--help"]).contains("ephemeral"),
    }
}

fn runnable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// The undo for a placement that did not finish: the copy goes, and the VM with it once one
/// was started. Disarmed by the one path that succeeds.
struct Unwind<'a> {
    bin: &'a Path,
    project: &'a Path,
    vm: bool,
    armed: bool,
    /// The project is a copy this backend made, and so is its to remove. `false` for a mounted
    /// worktree ([`mounts`]): the project is the operator's own worktree.
    remove: bool,
}

impl Drop for Unwind<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.vm {
            // Bounded, because this is an undo and an undo that never returns is a placement that
            // never fails: a client waiting on a reply that is not coming is exactly the shape
            // [`CLIENT_TIMEOUT`] exists for.
            let _ = crate::rpc::run_bounded(
                self.bin,
                &[
                    "down".to_string(),
                    "--project".to_string(),
                    self.project.display().to_string(),
                ],
                CLIENT_TIMEOUT,
            );
        }
        if self.remove {
            let _ = std::fs::remove_dir_all(self.project);
        }
    }
}

/// The `Confinement` a firecode job runs under: the VM. `wrap` is the client
/// invocation, and the shell is empty because `firecode in` takes the command
/// string itself and runs it under `bash -lc` in the guest.
pub struct FirecodeConfinement {
    bin: PathBuf,
    project: PathBuf,
    /// The cargo dependency sources this VM's guest can read ([`dep_sources_disclosure`]): a job's
    /// account of its boundary has to say what the guest reaches, or it says less than the truth.
    dep_sources: Vec<PathBuf>,
}

impl FirecodeConfinement {
    pub fn new(bin: PathBuf, project: PathBuf, dep_sources: Vec<PathBuf>) -> Self {
        FirecodeConfinement {
            bin,
            project,
            dep_sources,
        }
    }

    /// The argv in front of the command, for a listing or a test.
    pub fn prefix(&self, cwd: &Path) -> Vec<String> {
        vec![
            self.bin.display().to_string(),
            "in".into(),
            "--project".into(),
            self.project.display().to_string(),
            "--cwd".into(),
            cwd.display().to_string(),
        ]
    }
}

impl Confinement for FirecodeConfinement {
    fn describe(&self) -> String {
        format!(
            "a firecode VM holding a copy of {}: that filesystem is the guest's and not this \
             box's - no host processes, no host devices.{} NOT confined: the guest's network \
             (unless firecode was told --no-net), and whatever firecode.layer installed. Killing \
             a job kills the `firecode in` client on the host; the guest command may run on \
             until the VM is brought down",
            self.project.display(),
            dep_sources_disclosure(&self.dep_sources)
        )
    }

    /// `None`, deliberately: [`Boundary`] is the namespace-shaped measurement bwrap gets, and a
    /// VM reported through that shape would be a measurement never taken. `describe` carries the
    /// VM fact.
    fn boundary(&self) -> Option<&Boundary> {
        None
    }

    fn wrap(&self, plan: &ConfinePlan<'_>) -> Result<Vec<String>, ExecError> {
        Ok(self.prefix(plan.cwd))
    }

    fn memory_is_elsewhere(&self) -> bool {
        true
    }
}

/// One VM, one project copy, for the life of the backend.
pub struct FirecodeBackend {
    bin: PathBuf,
    /// The copy the guest holds, at this same path inside.
    project: PathBuf,
    /// Where the copy came from.
    source: PathBuf,
    processes: Option<Arc<HostProcesses>>,
    writable: bool,
    /// The sibling directory `down` will leave the guest's tree in, once known.
    landed: std::sync::Mutex<Option<PathBuf>>,
    /// The run id, from `firecode info --json`, for a listing.
    run: String,
    /// Why the copy has none of its source's layers, when it has none - a `layer inherit`
    /// this firecode does not have, or one that refused. Said in [`ExecBackend::describe`].
    layers: Option<String>,
    /// [`FirecodeSpec::verify`], kept to name the check beside its verdict.
    verify: Option<String>,
    /// Whether this backend brought the VM up and so brings it down. `false` for a session
    /// attached to an ancestor's VM ([`FirecodeBackend::attach`]): the VM is the ancestor's, and a
    /// child that ends must not take its parent's machine with it.
    owns: bool,
    /// The project is the source itself, mounted, never a copy ([`mounts`]): a git worktree
    /// on a Mac, which firecode shares into the guest read-write. Nothing of it is ever removed
    /// here, and its work is where it always was.
    mounted: bool,
    /// The project is a whole folder mounted read-write ([`FirecodeSpec::mount_rw`]), not a
    /// worktree - said differently in the answer.
    mount_rw: bool,
    /// The run of an already-running VM this backend joined instead of booting one, when it did.
    /// Joined is not owned: the VM is brought down by whoever started it.
    joined: Option<String>,
    /// The wall clock on one control command in the guest, a field only so a test that measures
    /// the deadline can set it to a second instead of waiting out the constant.
    guest_timeout: Duration,
    /// [`boot::Admitted::note`]: how long the boot queued and what deadline the load gave it.
    boot: Option<String>,
    /// The perimeter's pairs: what a guest command is spelled with, and what it must be refused
    /// over, because `firecode in` carries no stdin and no descriptor to hand a secret's value on.
    env: Vec<(String, String)>,
    env_secrets: Vec<(String, String)>,
    /// The source's HEAD when the copy was made: a guest HEAD past it is work.
    base: Option<String>,
    /// [`FirecodeSpec::exclude`]: a path the copy left out is not a change in it.
    exclude: Vec<String>,
    /// What [`Self::rescue`] carried out of the guest before `down`, or why it could not.
    rescued: std::sync::Mutex<Option<Result<keep::Rescue, String>>>,
    /// Why the booted copy was kept instead of removed.
    kept: std::sync::Mutex<Option<String>>,
    /// The pooled VM this backend took ([`FirecodeSpec::pool_take`]), by firecode's own name: its
    /// end hands it back with `pool return` instead of bringing it down.
    pool: Option<String>,
    /// What this VM is for, which decides what a `pool return` refusal may do about it: a
    /// reviewer's VM is killed when its guest still runs, because its work is a verdict.
    purpose: cli::Purpose,
    /// The cargo dependency sources this VM was booted with ([`FirecodeSpec::dep_sources`]), which
    /// the guest can read: [`ExecBackend::describe`] states them, because a boundary is what the
    /// guest CANNOT reach and a sentence that left them out would be a false one.
    dep_sources: Vec<PathBuf>,
}

impl std::fmt::Debug for FirecodeBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "FirecodeBackend({} from {})",
            self.project.display(),
            self.source.display()
        )
    }
}

/// This box's cargo dependency sources that are there: `<cargo home>/git` and `<cargo home>/registry`.
/// A guest's cargo home is its image's, so a git-dependency checkout - rano is one - exists nowhere in
/// it, and a child that wanted one asked the operator. `~/.cargo` is not bound: it holds the credentials.
pub fn dep_sources() -> Vec<PathBuf> {
    let home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
    dep_sources_in(home.as_deref())
}

/// [`dep_sources`] for a cargo home the caller names, so a test never sets `$CARGO_HOME` under
/// every other reader of it in the binary. A directory that is not here is not bound: an
/// `--add-dir` naming nothing is a boot firecode refuses.
pub fn dep_sources_in(cargo_home: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = cargo_home else {
        return Vec::new();
    };
    [home.join("git"), home.join("registry")]
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

/// The sentence every account of a guest carries about the ONE thing it reads beyond its project,
/// so a boundary is never described as narrower than it is. Empty when nothing is bound, because a
/// host with no `~/.cargo` must not be described as though it had one.
pub fn dep_sources_disclosure<S: AsRef<Path>>(dirs: &[S]) -> String {
    if dirs.is_empty() {
        return String::new();
    }
    let list = dirs
        .iter()
        .map(|d| format!("`{}`", d.as_ref().display()))
        .collect::<Vec<_>>()
        .join(" and ");
    format!(
        " It also reads the cargo dependency sources of the machine it was booted on, {list}, \
         read-only at the paths they have there: `<cargo home>/git/db` is a bare clone of EVERY \
         git-dependency repository built on that machine, so a private dependency's source is \
         readable inside, and so is any URL a `Cargo.toml` put in one of their configs."
    )
}

/// Whether a VM placement on `source` mounts it rather than copying it: a git worktree on a Mac
/// is shared into the guest read-write, so the child works in the real worktree. Anything else is
/// copied. A worktree, not a submodule: only a worktree's `.git` names a `worktrees/` directory.
pub fn mounts(source: &Path) -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    std::fs::read_to_string(source.join(".git"))
        .map(|t| {
            t.lines()
                .next()
                .and_then(|l| l.strip_prefix("gitdir:"))
                .is_some_and(|d| d.contains("/worktrees/"))
        })
        .unwrap_or(false)
}

/// Where the VM of a session placed on `source` holds its project - the source itself when it
/// is mounted ([`mounts`]), the session's copy under the cache otherwise. What a child attaching
/// to that VM names it by.
pub fn project_for(source: &Path, session_id: &str) -> PathBuf {
    if mounts(source) {
        source.to_path_buf()
    } else {
        FirecodeBackend::project_of(session_id)
    }
}

/// The run of a VM already up with `folder` itself mounted read-write, if there is one - asked
/// of firecode (`info --json`, whose `mount` says how a run holds its project), so a VM holding a
/// COPY of the folder is never mistaken for one holding the folder.
fn running_rw(bin: &Path, folder: &Path) -> Option<String> {
    // Bounded ([`CLIENT_TIMEOUT`]): `info` is a client call, and a placement cannot wait for ever
    // on one.
    let out = match crate::rpc::run_bounded(
        bin,
        &[
            "info".to_string(),
            "--json".to_string(),
            "--project".to_string(),
            folder.display().to_string(),
        ],
        CLIENT_TIMEOUT,
    ) {
        crate::rpc::Ended::Answered(out) => out,
        _ => return None,
    };
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    if v.get("mount").and_then(|m| m.as_str()) != Some("rw") {
        return None;
    }
    let held = v.get("project").and_then(|p| p.as_str())?;
    let same = std::fs::canonicalize(held).ok()? == std::fs::canonicalize(folder).ok()?;
    let run = v.get("run").and_then(|r| r.as_str()).unwrap_or_default();
    (same && !run.is_empty()).then(|| run.to_string())
}

/// What to boot.
#[derive(Debug, Clone)]
pub struct FirecodeSpec {
    /// The tree to copy: the one repository the work is in, and not the directory a session was
    /// started in when the two are different, because the copy is the guest's whole world. Filled
    /// by `Config::vm_copy_source`, the one resolution of what this session's VM copies.
    pub source: PathBuf,
    /// Copies live under here - `$XDG_CACHE_HOME/letibot/firecode`, else `~/.cache/letibot/firecode`.
    pub cache: PathBuf,
    /// A name for the copy: the child session's id.
    pub name: String,
    /// Names not to copy at any depth: build output and other worktrees, because the workspace is
    /// not always the repository, so an exclude anchored at it would walk past `letibot/target`
    /// and the worktrees beside it.
    pub exclude: Vec<String>,
    /// The most the copy may weigh, in bytes, measured by a dry run before anything is written. A
    /// copy over this is refused with the size named. `LETIBOT_FIRECODE_COPY_MAX` overrides the
    /// default of 8 GiB.
    pub copy_max: u64,
    /// Handed to `firecode up` after `--project`: `--mem`, `--vcpu`, `--add-dir`, `--host-port`.
    /// The operator's, verbatim: this backend does not know firecode's option table.
    pub up_args: Vec<String>,
    /// The cargo dependency sources this box has, bound into the guest read-only at the paths they
    /// have here ([`dep_sources`]). A field rather than a call in [`FirecodeBackend::up`], so a test
    /// names its own directories instead of `$CARGO_HOME`, which its siblings would see set.
    pub dep_sources: Vec<PathBuf>,
    /// `write` refused (a read-only downgrade).
    pub writable: bool,
    /// `processes()` present (an exec downgrade removes it).
    pub exec: bool,
    /// The firecode CLI to run, when the caller names one. `None` is [`firecode_available`]'s
    /// answer. A field and not the environment, so a test with a stub can say which without racing
    /// every other reader of `$FIRECODE_BIN` in the process.
    pub bin: Option<PathBuf>,
    /// The acceptance check, handed to `firecode up --verify`: firecode runs it in the project
    /// when the VM is brought down and records its exit status, which [`ExecBackend::close`]
    /// reports, so a placed child's "done" is not the child's word.
    pub verify: Option<String>,
    /// The source itself, mounted read-write, never a copy (`firecode up --mount-rw`): the folder
    /// the session works in, so edits, worktrees beside a repository and commits land on the host
    /// as they are made. A VM already running with it mounted is joined, not booted again.
    pub mount_rw: bool,
    /// The owner this VM belongs to: the session id. It is passed to `firecode up` as the
    /// [`cli::Stamp`] item 1 asks for (`--owner letibot:<session>:<pid>`, `--owner-project`,
    /// `--purpose`, `--reuse`) and also written into firecode's own run directory as `owner`,
    /// which is the stamp a discovery pass reads with no store and no daemon
    /// (`docs/lifecycle.md` d.4).
    pub owner: Option<String>,
    /// What this run is for, and whether its VM goes back to the pool: the rest of the stamp.
    pub purpose: cli::Purpose,
    pub reuse: bool,
    /// The project key the stamp names (`--owner-project`): twelve hex, the store's spelling.
    /// [`FirecodeSpec::for_box`] fills it from the boot source, so every caller gets it for free.
    pub owner_project: Option<String>,
    /// Take a pooled VM of this purpose before booting one, and hand it back asleep at the end
    /// (`pool take` / `pool return --sleep`): item 4's policy, and only a reviewer's.
    pub pool_take: bool,
    /// The VM's state goes when its copy-out is published (`FIRECODE_EPHEMERAL=1`): the default,
    /// because a stopped package VM's 32 GiB layer is what filled this box's root disk. A session
    /// that is resumable on purpose sets this false and opts out of the whole point.
    pub ephemeral: bool,
    /// Where firecode keeps a project's state layers (`FIRECODE_STATE`), from `[firecode] state`.
    pub state: Option<PathBuf>,
    /// Where firecode keeps a run's own directory (`FIRECODE_RUNS`), from `[firecode] runs`.
    pub runs: Option<PathBuf>,
    /// The box's boot queue. `None` boots at once, still with the load-scaled deadline.
    pub boot: Option<boot::BootQueue>,
    /// `[dotenv] carry_to_vm`: whether the copy keeps the project's `.env` files. False - the
    /// default - means they are REMOVED from the copy, because a guest is another machine and these
    /// files hold credentials. A mounted folder is the operator's own tree and is never touched.
    pub dotenv_carry_vm: bool,
    /// Whether the spawn this VM is being booted for has been stopped: asked before the copy, while
    /// it runs, before the boot, and while the boot is in flight, so an opening that nobody wants
    /// any more stops where it is instead of delivering a VM five minutes later.
    pub stop: crate::builtins::task::Stop,
}

impl FirecodeSpec {
    /// [`FirecodeSpec::new`], with what this box's `[firecode]` and `[gc]` tables say: where the
    /// state layers and the run directories go, and the ephemerality this tree wants.
    ///
    /// Every package VM is ephemeral (`FIRECODE_EPHEMERAL=1`): a stopped VM's 32 GiB layer plus
    /// its copy fills a root disk fast. A session resumable on purpose sets the field back.
    pub fn for_box(source: impl Into<PathBuf>, name: impl Into<String>) -> Self {
        let settings = crate::lifecycle::Settings::load_or_default();
        let mut spec = FirecodeSpec::new(source, name);
        spec.ephemeral = true;
        spec.state = settings.firecode_state;
        spec.runs = settings.firecode_runs;
        spec.boot = Some(boot::BootQueue::for_box());
        spec.owner_project = Some(cli::project_key(&spec.source));
        spec
    }

    pub fn new(source: impl Into<PathBuf>, name: impl Into<String>) -> Self {
        // `$XDG_CACHE_HOME` first, as the XDG spec has it: a test points it at its own root.
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
            .map(|c| c.join("letibot").join("firecode"))
            .unwrap_or_else(|| PathBuf::from(".letibot-firecode"));
        FirecodeSpec {
            source: source.into(),
            cache,
            name: name.into(),
            exclude: vec![
                "target".into(),
                ".claude/worktrees".into(),
                "node_modules".into(),
                // The registrations of the source's other worktrees. A copy has none of them,
                // and firecode's shared-tree guard counts them: a copy of this repository was
                // refused as the shared checkout of a repository with 28 worktrees.
                ".git/worktrees".into(),
            ],
            up_args: Vec::new(),
            dep_sources: dep_sources(),
            writable: true,
            exec: true,
            bin: None,
            verify: None,
            mount_rw: false,
            owner: None,
            purpose: cli::Purpose::Session,
            reuse: false,
            owner_project: None,
            pool_take: false,
            ephemeral: true,
            state: None,
            runs: None,
            boot: None,
            // Off by default: a `.env` holds credentials, and a guest is another machine.
            dotenv_carry_vm: false,
            stop: crate::builtins::task::Stop::none(),
            copy_max: std::env::var("LETIBOT_FIRECODE_COPY_MAX")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(DEFAULT_COPY_MAX),
        }
    }

    /// The stamp this run is started with, when the caller named the session it is for. `None` is
    /// a placement that owns itself (a gate's or a test's own VM), and it passes no owner.
    pub fn stamp(&self) -> Option<cli::Stamp> {
        let session = self.owner.as_ref()?;
        let mut stamp = cli::Stamp::here(session, self.purpose);
        stamp.project = self.owner_project.clone();
        stamp.reuse = self.reuse || self.purpose.reusable();
        Some(stamp)
    }
}

/// 8 GiB: room for one repository, and none for a folder of them. The one repository the work is
/// in measures about 1.2 GiB after the excludes, while the folder above it measures 72.8 GiB, and
/// that is the shape the ceiling exists to refuse. `LETIBOT_FIRECODE_COPY_MAX` is the override.
pub const DEFAULT_COPY_MAX: u64 = 8 * 1024 * 1024 * 1024;

/// The layer a package VM boots, in bytes: 32 GiB, because the image's own is 16 and a debug build
/// of this workspace's test binaries fills that (`ld` dies of a bus error, not of a compile).
pub const LAYER_SIZE_BYTES: u64 = 32 * 1024 * 1024 * 1024;

/// The pairs `firecode up` is given: firecode reads the layer's size from its environment and not
/// from a flag, so it goes on the boot client alone rather than in this process's own environment.
fn layer_env() -> Vec<(String, String)> {
    vec![(
        "FIRECODE_LAYER_SIZE".to_string(),
        LAYER_SIZE_BYTES.to_string(),
    )]
}

/// Item 4's first half: `firecode pool take --project <source> --purpose <p>` before anything is
/// copied or booted. A VM that comes back is RESUMED and joined, never copied: its tree is the
/// pool's. `None` is the ordinary answer (nothing pooled, or a firecode without the verb) and the
/// caller boots fresh.
fn take_pooled(spec: &FirecodeSpec, bin: &Path) -> Result<Option<FirecodeBackend>, BackendError> {
    let taken = match cli::take(bin, &spec.source, spec.purpose) {
        Ok(t) => t,
        Err(e) if e.is_missing() => return Ok(None),
        // A firecode older than the pool, or one whose pool refused: a boot, said once.
        Err(e) => {
            eprintln!("letibot: no pooled VM: {}", e.sentence());
            return Ok(None);
        }
    };
    let (Some(name), Some(path)) = (taken.name.clone(), taken.project_path.clone()) else {
        return Ok(None);
    };
    if !taken.taken {
        return Ok(None);
    }
    let mut b = FirecodeBackend::attach(Some(bin.to_path_buf()), path, spec.writable, spec.exec)?;
    // It IS this backend's to hand back: `owns` is what makes its drop return the VM to the pool.
    b.owns = true;
    b.pool = Some(name);
    b.purpose = spec.purpose;
    b.source = spec.source.clone();
    b.mounted = false;
    Ok(Some(b))
}

/// And the pairs that decide where a VM's disks live and whether it leaves any (`docs/lifecycle.md`
/// d.5's firecode rows): `FIRECODE_EPHEMERAL=1` unless the owner is resumable on purpose, and the
/// box's `[firecode] state`/`runs` when it named them.
///
/// Environment rather than flags, deliberately: an older firecode ignores a variable it does not
/// know, where an unknown flag is a boot that fails. [`FirecodeSpec::ephemeral`]'s capability is
/// then a note, not a precondition.
fn firecode_env(spec: &FirecodeSpec) -> Vec<(String, String)> {
    let mut out = layer_env();
    if spec.ephemeral {
        out.push(("FIRECODE_EPHEMERAL".to_string(), "1".to_string()));
    }
    if let Some(state) = &spec.state {
        out.push(("FIRECODE_STATE".to_string(), state.display().to_string()));
    }
    if let Some(runs) = &spec.runs {
        out.push(("FIRECODE_RUNS".to_string(), runs.display().to_string()));
    }
    // The same facts as the flags `up` is given, for a firecode older than them: the flags win
    // where both are read, so passing both can never disagree.
    if let Some(stamp) = spec.stamp() {
        out.extend(stamp.env());
    }
    out
}

impl FirecodeBackend {
    /// Copy the workspace, boot a VM on the copy, and wait until it takes
    /// commands. Every failure names the door: the copy, the boot, or the first
    /// command.
    pub fn up(spec: &FirecodeSpec) -> Result<FirecodeBackend, BackendError> {
        // Resolved to an absolute path, once, here, so every job runs the client the placement
        // found rather than looking `firecode` up again under the job's own environment, which
        // the exec layer clears. A missing CLI fails here, by name.
        let bin = match &spec.bin {
            Some(b) if runnable(b) => b.clone(),
            Some(b) => {
                return Err(BackendError::Io(format!(
                    "{} is not a program this host can run",
                    b.display()
                )));
            }
            None => firecode_available().map_err(BackendError::Io)?,
        };
        // Item 4: a reviewer's VM comes from the pool when firecode has one for this project - a
        // sleeping VM of the right purpose, resumed rather than booted. A take that answers
        // `taken: false` (or a firecode with no `pool` verb) is a boot, not a failure.
        if spec.pool_take
            && let Some(b) = take_pooled(spec, &bin)?
        {
            return Ok(b);
        }
        // The folder itself, read-write: joined if a VM already holds it mounted, booted with
        // `--mount-rw` otherwise. Never a copy, never removed - it is the operator's folder.
        if spec.mount_rw
            && let Some(run) = running_rw(&bin, &spec.source)
        {
            let mut b =
                FirecodeBackend::attach(Some(bin), spec.source.clone(), spec.writable, spec.exec)?;
            b.mounted = true;
            b.mount_rw = true;
            b.joined = Some(run);
            return Ok(b);
        }
        // The slot is held through the copy, the boot and the first command, and released when
        // `admitted` drops, on every path out of here.
        let admitted = match &spec.boot {
            Some(q) => q
                .admit(&spec.name, &boot::LoadSample::read)
                .map_err(BackendError::Io)?,
            None => boot::Admitted::unqueued(boot::LoadSample::read()),
        };
        let mounted = spec.mount_rw || mounts(&spec.source);
        let project = if mounted {
            spec.source.clone()
        } else {
            spec.cache.join(&spec.name)
        };
        if !mounted && project.exists() {
            return Err(BackendError::Io(format!(
                "{} already exists; a child's copy is made once and named by its session",
                project.display()
            )));
        }
        if !mounted {
            std::fs::create_dir_all(&spec.cache).map_err(|e| BackendError::Io(e.to_string()))?;
        }
        // From here every failure takes the copy with it, and the VM once there is one: the `?`
        // on a spawn error would otherwise return past the `remove_dir_all` that only a refused
        // status reaches.
        let mut unwind = Unwind {
            bin: &bin,
            project: &project,
            vm: false,
            armed: true,
            remove: !mounted,
        };
        if !mounted {
            copy_tree(
                &spec.source,
                &project,
                &spec.exclude,
                spec.copy_max,
                &spec.stop,
            )?;
            own_git(&project, &spec.source)?;
            // The project's `.env` files: rsync brought the source's, and `[dotenv] carry_to_vm`
            // decides whether they stay. Off by default - these files hold credentials and a guest
            // is another machine - so they are REMOVED from the copy; on, and they are 0600 and
            // git-ignored in it. A mounted folder is the operator's own tree and takes neither.
            for why in crate::dotenv::carry::settle_vm_copy(&project, spec.dotenv_carry_vm) {
                eprintln!("letibot: {why}");
            }
        }

        // The layers and the boot are the two things left that cost minutes, and neither is worth
        // starting for a spawn that has been stopped: the copy goes with the unwind above.
        if spec.stop.hit() {
            return Err(BackendError::Io(
                crate::builtins::task::stopped_while_opening(
                    "copying the tree this VM was to be booted on",
                ),
            ));
        }

        // Layers are attached to a PATH, and the copy has a path of its own: the source's
        // toolchain layers are what the guest needs to build this tree. A firecode without the
        // verb still boots the copy on its base image. Mounted, there is nothing to inherit onto.
        let layers = if mounted {
            None
        } else {
            let args = vec![
                "layer".to_string(),
                "inherit".to_string(),
                spec.source.display().to_string(),
                "--project".to_string(),
                project.display().to_string(),
            ];
            match crate::rpc::run_bounded(&bin, &args, LAYER_TIMEOUT) {
                crate::rpc::Ended::Answered(out) if out.status.success() => None,
                crate::rpc::Ended::Answered(out) => {
                    let said = String::from_utf8_lossy(&out.stderr).into_owned();
                    let why = if said.contains("usage:") && !said.contains("inherit") {
                        "this firecode has no `layer inherit`".to_string()
                    } else {
                        format!("`layer inherit` refused: {}", said.trim())
                    };
                    Some(format!(
                        "no layer inheritance ({why}); the guest builds on base-image toolchains"
                    ))
                }
                crate::rpc::Ended::TimedOut => Some(format!(
                    "no layer inheritance (`layer inherit` did not answer within {} s, and was \
                     killed with everything it had started); the guest builds on base-image \
                     toolchains",
                    LAYER_TIMEOUT.as_secs()
                )),
                crate::rpc::Ended::Unstartable(why) => Some(format!(
                    "no layer inheritance ({why}); the guest builds on base-image toolchains"
                )),
            }
        };

        let mut args = vec![
            "up".to_string(),
            "--project".to_string(),
            project.display().to_string(),
        ];
        // The dependency sources the guest has not got: read-only at their own paths, so a
        // `~/.cargo/git/checkouts/...` read resolves inside the VM as it does out here. Before
        // the caller's own words, which are the operator's and may repeat a flag.
        for dir in &spec.dep_sources {
            args.push("--add-dir".to_string());
            args.push(dir.display().to_string());
        }
        args.extend(spec.up_args.iter().cloned());
        // Item 1: every run letibot starts says who owns it, in which project, and what for - the
        // flags a firecode that has them reads, and the pairs beside them for one that has not.
        if let Some(stamp) = spec.stamp() {
            args.extend(stamp.flags());
        }
        if spec.mount_rw {
            args.push("--mount-rw".to_string());
        }
        if let Some(check) = &spec.verify {
            args.push("--verify".to_string());
            args.push(check.clone());
        }
        let stop = || spec.stop.hit();
        let up = match crate::rpc::run_bounded_env_until(
            &bin,
            &args,
            admitted.up,
            &firecode_env(spec),
            &stop,
        ) {
            crate::rpc::Ended::Answered(out) => out,
            // A stop reached the boot in flight: the client was killed with everything it started,
            // so the run is told to go down and the copy goes with it, and the answer says which
            // of the two endings this was rather than blaming a deadline that never passed.
            crate::rpc::Ended::TimedOut if spec.stop.hit() => {
                unwind.vm = true;
                return Err(BackendError::Io(
                    crate::builtins::task::stopped_while_opening("booting the VM"),
                ));
            }
            crate::rpc::Ended::TimedOut => {
                // A boot nobody can see the end of is not a VM to hand to a session. The run
                // may exist, so the unwind below is told to bring one down - bounded since
                // [`CLIENT_TIMEOUT`] is what `down` is given - and the copy goes with it.
                unwind.vm = true;
                return Err(BackendError::Io(format!(
                    "`firecode up` did not answer within {} s ({}): it was killed together with \
                     everything it had started, the VM it may have booted is being brought down, \
                     and the copy of {} it was booted on is removed. Nothing was placed",
                    admitted.up.as_secs(),
                    admitted.said(),
                    spec.source.display()
                )));
            }
            crate::rpc::Ended::Unstartable(why) => return Err(BackendError::Io(why)),
        };
        if !up.status.success() {
            return Err(BackendError::Io(format!(
                "firecode up refused ({}, at {}): {}",
                up.status,
                admitted.said(),
                String::from_utf8_lossy(&up.stderr).trim()
            )));
        }
        // A stop that landed in the instant between the client answering and here: the VM is up,
        // so the unwind brings it down rather than leaving it for a session that never opens.
        if spec.stop.hit() {
            unwind.vm = true;
            return Err(BackendError::Io(
                crate::builtins::task::stopped_while_opening("booting the VM"),
            ));
        }
        unwind.vm = true;
        let run = run_id(&bin, &project).unwrap_or_default();
        // The stamp, again in firecode's own run directory: `--owner` is the newer door, and this
        // file is what a discovery pass with no store reads.
        if let Some(stamp) = spec.stamp()
            && let Some(runs) = held::runs_dir(&bin)
        {
            let _ = std::fs::write(runs.join(&run).join("owner"), stamp.owner());
        }

        let processes = if spec.exec {
            let confine =
                FirecodeConfinement::new(bin.clone(), project.clone(), spec.dep_sources.clone());
            let host = HostProcesses::confined(project.clone(), Box::new(confine))
                .map_err(|e| BackendError::Io(format!("process host for the VM: {e}")))?
                // The command string goes to `firecode in` as ONE argument, which the guest runs
                // under bash -lc, so there is no shell in front of it here and no console shell
                // either: a second shell would be put in front of a command that already has one.
                .with_shell(Vec::new())
                .with_console_shell(Vec::new());
            Some(Arc::new(host))
        } else {
            None
        };
        unwind.armed = false;
        drop(unwind);
        LIVE.lock().unwrap_or_else(|e| e.into_inner()).push(Live {
            session: spec.name.clone(),
            bin: bin.clone(),
            project: project.clone(),
            run: run.clone(),
            mounted,
        });
        let mut b = FirecodeBackend {
            bin,
            project,
            source: spec.source.clone(),
            processes,
            writable: spec.writable,
            landed: std::sync::Mutex::new(None),
            run,
            layers,
            verify: spec.verify.clone(),
            owns: true,
            mounted,
            mount_rw: spec.mount_rw,
            joined: None,
            guest_timeout: GUEST_TIMEOUT,
            boot: None,
            env: Vec::new(),
            env_secrets: Vec::new(),
            base: None,
            exclude: Vec::new(),
            rescued: std::sync::Mutex::new(None),
            kept: std::sync::Mutex::new(None),
            pool: None,
            purpose: spec.purpose,
            dep_sources: spec.dep_sources.clone(),
        };
        if !mounted {
            b.base = keep::git_head(&spec.source);
            b.exclude = spec.exclude.clone();
        }
        // Prove the door works before handing the backend over: a VM that came
        // up and cannot take a command is a boot, not a backend.
        b.guest_within(&b.project, "true", admitted.probe)
            .map_err(|e| {
                BackendError::Io(format!(
                    "the VM is up but takes no command (at {}): {e}",
                    admitted.said()
                ))
            })?;
        b.boot = admitted.note();
        Ok(b)
    }

    /// A session in a VM another session brought up: a child of a VM-placed session runs in that
    /// same VM. No copy, no boot, no layers of its own: the tree, the toolchain and the memory
    /// are the parent's. Never brought down by this backend ([`Self::owns`]).
    pub fn attach(
        bin: Option<PathBuf>,
        project: PathBuf,
        writable: bool,
        exec: bool,
    ) -> Result<FirecodeBackend, BackendError> {
        let bin = match bin {
            Some(b) if runnable(&b) => b,
            Some(b) => {
                return Err(BackendError::Io(format!(
                    "{} is not a program this host can run",
                    b.display()
                )));
            }
            None => firecode_available().map_err(BackendError::Io)?,
        };
        let run = run_id(&bin, &project).unwrap_or_default();
        let processes = if exec {
            // The parent's VM, booted with whatever this box binds: this process answers for the
            // same box, so the job's account names the same sources the boot did.
            let confine = FirecodeConfinement::new(bin.clone(), project.clone(), dep_sources());
            let host = HostProcesses::confined(project.clone(), Box::new(confine))
                .map_err(|e| BackendError::Io(format!("process host for the VM: {e}")))?
                .with_shell(Vec::new())
                .with_console_shell(Vec::new());
            Some(Arc::new(host))
        } else {
            None
        };
        let b = FirecodeBackend {
            bin,
            source: project.clone(),
            project,
            processes,
            writable,
            landed: std::sync::Mutex::new(None),
            run,
            layers: None,
            verify: None,
            owns: false,
            mounted: false,
            mount_rw: false,
            joined: None,
            guest_timeout: GUEST_TIMEOUT,
            boot: None,
            env: Vec::new(),
            env_secrets: Vec::new(),
            base: None,
            exclude: Vec::new(),
            rescued: std::sync::Mutex::new(None),
            kept: std::sync::Mutex::new(None),
            pool: None,
            purpose: cli::Purpose::Session,
            // The VM is the parent's, booted with whatever that session's box binds; this process
            // answers for the same box, and is the only account a child can give.
            dep_sources: dep_sources(),
        };
        // The parent's VM has to be up and taking commands, or there is nothing to run in.
        b.guest("true").map_err(|e| {
            BackendError::Io(format!(
                "the parent's VM takes no command (is it still up?): {e}"
            ))
        })?;
        Ok(b)
    }

    /// A backend standing for a VM this process already booted, built from its record rather than
    /// from a boot: the door a close uses when the thread that owns the harness cannot be reached.
    fn from_record(live: Live) -> FirecodeBackend {
        FirecodeBackend {
            bin: live.bin,
            source: live.project.clone(),
            project: live.project,
            processes: None,
            writable: false,
            landed: std::sync::Mutex::new(None),
            run: live.run,
            layers: None,
            verify: None,
            owns: true,
            mounted: live.mounted,
            mount_rw: false,
            joined: None,
            guest_timeout: GUEST_TIMEOUT,
            boot: None,
            env: Vec::new(),
            env_secrets: Vec::new(),
            base: None,
            exclude: Vec::new(),
            rescued: std::sync::Mutex::new(None),
            kept: std::sync::Mutex::new(None),
            pool: None,
            purpose: cli::Purpose::Session,
            // This record is a close's door, not an account: it describes nothing, so it names
            // what this box binds rather than carrying a second copy of the boot's answer.
            dep_sources: dep_sources(),
        }
    }

    /// Where a session's own VM's copy lives - the project `up` names after it.
    pub fn project_of(session_id: &str) -> PathBuf {
        FirecodeSpec::new(PathBuf::new(), session_id)
            .cache
            .join(session_id)
    }

    /// How long this VM's boot queued and the deadline the load gave it, when either was not the
    /// ordinary one. The session shows it as a row.
    pub fn boot_note(&self) -> Option<&str> {
        self.boot.as_deref()
    }

    /// Whether this backend brought its VM up - `false` when attached to an ancestor's.
    pub fn owns_vm(&self) -> bool {
        self.owns
    }

    /// The perimeter's own pairs, for every command of this session. A pair whose value is a
    /// secret is carried but cannot be spelled, so a foreground call that needs one is refused: see
    /// [`ExecBackend::run`].
    pub fn with_env(
        mut self,
        env: Vec<(String, String)>,
        secrets: Vec<(String, String)>,
    ) -> FirecodeBackend {
        self.env = env;
        self.env_secrets = secrets;
        self
    }

    pub fn project(&self) -> &Path {
        &self.project
    }

    /// The host-side process host, for the monitor registry it carries.
    pub fn host_processes(&self) -> Option<&Arc<HostProcesses>> {
        self.processes.as_ref()
    }

    pub fn run_id(&self) -> &str {
        &self.run
    }

    /// The deadline this backend gives one control command in the guest, as a test may set
    /// it - production never calls this, which is why the default is the constant rather than a
    /// field a caller has to fill in (the same shape as [`crate::remote::Ssh::with_bound`]).
    #[cfg(test)]
    fn with_guest_timeout(mut self, within: Duration) -> Self {
        self.guest_timeout = within;
        self
    }

    /// The sibling directory the guest's tree landed in after `down`, when known.
    pub fn landed(&self) -> Option<PathBuf> {
        self.landed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// One command in the guest, at the project root: stdout+stderr merged, and
    /// the exit status. Not through the job machinery - a file read is not a job.
    fn guest(&self, command: &str) -> Result<(Vec<u8>, i32), BackendError> {
        self.guest_in(&self.project, command)
    }

    fn guest_in(&self, cwd: &Path, command: &str) -> Result<(Vec<u8>, i32), BackendError> {
        self.guest_within(cwd, command, self.guest_timeout)
    }

    /// One command in the guest, under a wall clock: `firecode in` waits for the guest's reply
    /// with no deadline of its own, so a lost reply is indistinguishable from a slow command.
    /// [`crate::rpc::run_bounded`] kills the whole process group at the deadline.
    fn guest_within(
        &self,
        cwd: &Path,
        command: &str,
        within: Duration,
    ) -> Result<(Vec<u8>, i32), BackendError> {
        let args = vec![
            "in".to_string(),
            "--project".to_string(),
            self.project.display().to_string(),
            "--cwd".to_string(),
            cwd.display().to_string(),
            command.to_string(),
        ];
        match crate::rpc::run_bounded(&self.bin, &args, within) {
            crate::rpc::Ended::Answered(out) => {
                let code = out.status.code().unwrap_or(-1);
                let mut bytes = out.stdout;
                if !out.stderr.is_empty() {
                    bytes.extend_from_slice(&out.stderr);
                }
                Ok((bytes, code))
            }
            crate::rpc::Ended::TimedOut => Err(BackendError::Io(guest_lost_its_reply(cwd, within))),
            crate::rpc::Ended::Unstartable(why) => {
                Err(BackendError::Io(format!("firecode in: {why}")))
            }
        }
    }

    /// A path as the guest sees it: absolute stays, relative is under the copy.
    fn guest_path(&self, path: &str) -> PathBuf {
        let p = Path::new(path);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.project.join(path)
        }
    }

    /// firecode's record of this run's copy-out, `runs/<run>/copy_out`: `pending` while it runs,
    /// then `done <path>`, `none` (nothing changed) or `failed`. `None` when there is no record.
    fn copy_out(&self) -> Option<String> {
        let dir = self.run_dir()?;
        std::fs::read_to_string(dir.join("copy_out"))
            .ok()
            .map(|t| t.trim().to_string())
    }

    /// The acceptance check's verdict, as firecode recorded it: `runs/<run>/verify-status`, or
    /// `missing` when it never reported. `None` when no check was asked for. The verdict is the
    /// harness's and it outranks whatever the child said about its own work.
    fn verdict(&self) -> Option<String> {
        let check = self.verify.as_ref()?;
        let status = self
            .run_dir()
            .and_then(|d| std::fs::read_to_string(d.join("verify-status")).ok())
            .map(|t| t.trim().to_string());
        // On the run when firecode moved it there (a mounted worktree keeps only the work),
        // in the delivered tree otherwise.
        let log = self
            .run_dir()
            .map(|d| d.join("verify.log"))
            .filter(|l| l.is_file())
            .or_else(|| self.landed().map(|p| p.join(".firecode-verify.log")))
            .map(|l| l.display().to_string())
            .unwrap_or_else(|| ".firecode-verify.log in the delivered work".into());
        Some(match status.as_deref() {
            Some("0") => format!("ACCEPTANCE CHECK PASSED: `{check}` exited 0 (log: {log})."),
            Some("missing") | Some("") | None => format!(
                "ACCEPTANCE CHECK GAVE NO VERDICT: `{check}` never reported. Treat the work as \
                 NOT done, whatever the subagent said."
            ),
            Some(code) => format!(
                "ACCEPTANCE CHECK FAILED: `{check}` exited {code} (log: {log}). The work is NOT \
                 done, whatever the subagent said."
            ),
        })
    }

    fn run_dir(&self) -> Option<PathBuf> {
        if self.run.is_empty() {
            return None;
        }
        let real = std::fs::canonicalize(&self.bin).ok()?;
        Some(real.parent()?.parent()?.join("runs").join(&self.run))
    }

    fn run_finished(&self) -> bool {
        if self.run.is_empty() {
            return false;
        }
        let Ok(real) = std::fs::canonicalize(&self.bin).or_else(|_| {
            // `firecode` on PATH: resolve it the way the shell would.
            std::env::var_os("PATH")
                .and_then(|p| {
                    std::env::split_paths(&p)
                        .map(|d| d.join(&self.bin))
                        .find(|c| c.is_file())
                })
                .ok_or(std::io::Error::other("not on PATH"))
                .and_then(std::fs::canonicalize)
        }) else {
            return false;
        };
        real.parent()
            .and_then(|bin| bin.parent())
            .map(|root| root.join("runs").join(&self.run).join("result").is_file())
            .unwrap_or(false)
    }

    /// Bring the VM down. Idempotent; called on drop. The copy the VM was booted
    /// on is removed afterwards: the result directory beside it is the record,
    /// and a copy per child would otherwise accumulate under the cache.
    pub fn down(&self) {
        // Not ours to bring down: an attached session's VM is its ancestor's.
        if !self.owns {
            return;
        }
        // Item 4's second half: a VM taken from the pool goes back to it asleep, never down. Its
        // tree is the pool's, so nothing here is copied out or removed.
        if self.pool.is_some() {
            self.return_to_pool();
            return;
        }
        let was_live = {
            let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let n = live.len();
            live.retain(|vm| vm.project != self.project);
            live.len() != n
        };
        // Once only, while the guest still answers: a second `down` finds nothing live.
        if was_live {
            self.rescue();
        }
        let before = siblings(&self.project);
        // Bounded: `down` is a client waiting on a reply, and a teardown that never returns holds
        // the daemon's worker. A `down` killed at its deadline changes nothing about the answer
        // below, which is firecode's own copy-out record.
        let _ = crate::rpc::run_bounded(
            &self.bin,
            &[
                "down".to_string(),
                "--project".to_string(),
                self.project.display().to_string(),
            ],
            CLIENT_TIMEOUT,
        );
        // firecode's own record decides, for as long as it says the copy-out is running: while it
        // says `pending` this waits, up to COPY_OUT_CAP; `done <path>` is where the work is;
        // `none` is a guest that changed nothing; `failed` keeps the copy, which is the only copy.
        let started = std::time::Instant::now();
        let mut recorded = false;
        // `failed` is the one record that keeps the copy on its own: it is the only place the
        // work is. `settled` is the other two: firecode said the work is out (`done`) or that
        // there was nothing to copy (`none`).
        let mut copy_out_failed = false;
        let mut settled = false;
        loop {
            match self.copy_out() {
                Some(r) if r == "pending" => {
                    recorded = true;
                    if started.elapsed() >= COPY_OUT_CAP {
                        break;
                    }
                }
                Some(r) if r.starts_with("done ") => {
                    let landed = PathBuf::from(r["done ".len()..].trim());
                    self.drop_rescue_held_by(&landed);
                    *self.landed.lock().unwrap_or_else(|e| e.into_inner()) = Some(landed);
                    settled = true;
                    break;
                }
                Some(r) if r == "none" => {
                    settled = true;
                    break;
                }
                Some(_failed) => {
                    copy_out_failed = true;
                    break;
                }
                None if recorded => break,
                None => {
                    let now = siblings(&self.project);
                    if let Some(new) = now.into_iter().find(|s| !before.contains(s)) {
                        *self.landed.lock().unwrap_or_else(|e| e.into_inner()) = Some(new);
                        break;
                    }
                    if self.run_finished() || started.elapsed() >= LEGACY_WAIT {
                        break;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        // Item 2: the VM is down and its work is wherever the copy-out put it, so firecode is told
        // the session has ended. A release that refuses - the guest's work was never copied out -
        // is the one answer that keeps the copy: nothing else holds that work.
        let refused = self.release_work();
        if refused.is_none()
            && !copy_out_failed
            && (settled || self.landed().is_some() || self.run_finished())
        {
            self.remove_copy();
        }
    }

    /// Bring the VM down and let NOTHING come back: the guest produced no work.
    ///
    /// A child stopped before its first turn ran made nothing to collect, and [`Self::down`] would
    /// still copy the guest's whole tree out (`debugfs -R rdump /` on a 5 GiB tree) and wait for
    /// firecode's record of it - minutes spent delivering nothing, after the session the work was
    /// for is over. `firecode down --discard --no-wait` is firecode's own door for it: the
    /// VM stops, no copy is taken, and the client returns at once.
    pub fn abandon(&self) -> Option<String> {
        if !self.owns {
            return Some(if self.mounted {
                format!(
                    "the session ran in a VM it joined (run {}), with {} mounted read-write: the \
                     VM stays up for the session that started it, and nothing was copied back",
                    self.joined.as_deref().unwrap_or(&self.run),
                    self.project.display()
                )
            } else {
                format!(
                    "the subagent ran in its parent's VM, in {}: that VM stays up for its parent, \
                     and nothing was copied back",
                    self.project.display()
                )
            });
        }
        if let Some(name) = &self.pool {
            // A pooled VM's tree is the pool's: it goes back asleep exactly as [`Self::down`] does.
            self.return_to_pool();
            return Some(format!(
                "this reviewer ran in the pooled VM `{name}`, which went back to the pool asleep. \
                 Nothing was copied back"
            ));
        }
        LIVE.lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|vm| vm.project != self.project);
        let said = crate::rpc::run_bounded(
            &self.bin,
            &[
                "down".to_string(),
                "--project".to_string(),
                self.project.display().to_string(),
                "--discard".to_string(),
                "--no-wait".to_string(),
            ],
            CLIENT_TIMEOUT,
        );
        // The copy this VM was booted on is not work: nothing ran in it. `remove_copy` still asks
        // `keep::holds_work` first, so a copy something did write to is kept and said, not deleted.
        self.remove_copy();
        let down = match said {
            crate::rpc::Ended::Answered(out) if out.status.success() => String::new(),
            crate::rpc::Ended::Answered(out) => format!(
                "; `firecode down --discard` answered {}: {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            _ => "; `firecode down --discard` did not answer, so the VM may still be coming down"
                .to_string(),
        };
        match self.kept.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            Some(why) => Some(format!(
                "the subagent ran no turn, so nothing was copied back - and the copy it was \
                 booted on was KEPT, because {why}{down}"
            )),
            None => Some(format!(
                "the subagent ran no turn, so nothing was copied back: the VM was stopped with \
                 `--discard` and the copy it was booted on removed{down}"
            )),
        }
    }

    /// Item 2: `firecode state release <name> --json` at the end of a session. `Ok` is work that
    /// came out (or nothing to extract) and the copy may go; `Err` is a refusal, whose holder
    /// keeps the copy and leaves a record the reaper retries the extraction from once.
    fn release_work(&self) -> Option<String> {
        let which = cli::Which::Project(&self.project);
        let released = match cli::release(&self.bin, which) {
            Ok(r) => r,
            // No firecode on this box, or one older than the `state` verb, whose usage line is
            // not a document: nothing to release, and nothing a person needs to hear.
            Err(e) if e.is_missing() => return None,
            Err(cli::Failure::Unreadable { .. }) => return None,
            Err(e) => {
                eprintln!("letibot: {}: {}", self.project.display(), e.sentence());
                return None;
            }
        };
        if released.work_is_out() {
            if let Some(dir) = self.project.parent() {
                cli::Unextracted::forget(dir, &self.name());
            }
            return None;
        }
        let line = released.sentence(&self.name());
        eprintln!("letibot: {line}");
        let record = cli::Unextracted {
            name: self.name(),
            run: self.run.clone(),
            project: self.project.display().to_string(),
            hint: released.hint.clone(),
            attempts: 0,
            flagged: false,
            since_ms: crate::lifecycle::now_ms() as u64,
        };
        if let Some(dir) = self.project.parent() {
            record.save(dir);
        }
        Some(line)
    }

    /// Item 4's second half: hand a taken VM back with `pool return --sleep`. A guest that still
    /// has a process REFUSES the return, and that refusal is answered with `--kill` only for a
    /// reviewer - a reviewer's work is a verdict that is already stored, never code somebody wants.
    fn return_to_pool(&self) -> Option<String> {
        let name = self.pool.as_ref()?;
        let line = match cli::give_back(&self.bin, name, false) {
            Ok(r) if r.returned => r.sentence(name),
            Ok(r) if r.still_running() && self.purpose == cli::Purpose::Reviewer => {
                let killed = cli::give_back(&self.bin, name, true);
                match killed {
                    Ok(k) => format!(
                        "{} Then killed, as a reviewer's: {}.",
                        r.sentence(name),
                        k.sentence(name)
                    ),
                    Err(e) => format!("{} {}", r.sentence(name), e.sentence()),
                }
            }
            Ok(r) => r.sentence(name),
            Err(e) => e.sentence(),
        };
        eprintln!("letibot: {line}");
        Some(line)
    }

    /// What this VM is called, when a name is a thing firecode knows: its project's own last
    /// segment (the session id a copy is named by).
    fn name(&self) -> String {
        self.project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.run.clone())
    }

    /// The copy the VM was booted on, gone once its work has landed - and never a mounted
    /// worktree, which is the operator's own and is where the work landed, nor a pooled VM's tree,
    /// which is firecode's and outlives every review that borrows it.
    fn remove_copy(&self) {
        if self.mounted || self.pool.is_some() {
            return;
        }
        if let Some(why) = keep::holds_work(&self.project, &self.source, &self.exclude) {
            eprintln!("letibot: keeping {}: {why}", self.project.display());
            *self.kept.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
            return;
        }
        let _ = std::fs::remove_dir_all(&self.project);
    }

    /// Where a rescue bundle is kept: beside the copy, so removing the copy never takes it.
    fn rescue_path(&self) -> PathBuf {
        let name = self
            .project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "copy".into());
        self.project.with_file_name(format!("{name}.rescue.bundle"))
    }

    /// The guest's commits and dirty tree, carried out as a bundle before the VM goes down.
    /// firecode's copy-out is the delivery; this is what survives when the copy-out is wrong.
    fn rescue(&self) {
        if self.mounted {
            return;
        }
        let project = shell_quote(&self.project.display().to_string());
        // The staging path is this copy's own: the three steps below are separate `firecode in`
        // round trips, and a shared name is a bundle lock two guests fight over.
        let staged = keep::guest_bundle(&self.project);
        let said = match self.guest(&keep::guest_stage_into(
            &project,
            self.base.as_deref(),
            &staged,
        )) {
            Ok((bytes, 0)) => String::from_utf8_lossy(&bytes).into_owned(),
            Ok((bytes, code)) => {
                return self.rescued_as(Err(format!(
                    "staging the guest's work failed (exit {code}): {}",
                    String::from_utf8_lossy(&bytes).trim()
                )));
            }
            Err(e) => return self.rescued_as(Err(format!("the guest did not answer: {e}"))),
        };
        let Some((head, commits, dirty)) = said.lines().find_map(keep::parse_stage) else {
            return;
        };
        let size = self
            .guest(&format!("wc -c < {staged}"))
            .ok()
            .and_then(|(b, _)| String::from_utf8_lossy(&b).trim().parse::<u64>().ok());
        if size.is_some_and(|n| n > keep::MAX_BUNDLE) {
            return self.rescued_as(Err(format!(
                "the guest's work is a bundle of {}, over the {} read out",
                human(size.unwrap_or(0)),
                human(keep::MAX_BUNDLE)
            )));
        }
        let bytes = match self.read(&staged) {
            Ok(b) => b,
            Err(e) => return self.rescued_as(Err(format!("reading the bundle out: {e}"))),
        };
        let bundle = self.rescue_path();
        if let Err(e) = std::fs::write(&bundle, &bytes) {
            return self.rescued_as(Err(format!("{}: {e}", bundle.display())));
        }
        // The bundle is the only copy of that work once the copy is removed, so what was read out
        // must name the head that was staged.
        if !keep::bundle_names(&bundle, &head) {
            let _ = std::fs::remove_file(&bundle);
            return self.rescued_as(Err(format!(
                "the bundle read out of the guest does not name its HEAD {head}: {}",
                bundle.display()
            )));
        }
        self.rescued_as(Ok(keep::Rescue {
            bundle,
            head,
            commits,
            dirty,
        }));
    }

    fn rescued_work(&self) -> bool {
        matches!(
            *self.rescued.lock().unwrap_or_else(|e| e.into_inner()),
            Some(Ok(_))
        )
    }

    fn rescued_as(&self, r: Result<keep::Rescue, String>) {
        *self.rescued.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
    }

    /// Where a branch bundle read out of the guest is written on this box: beside the copy, as
    /// the rescue bundle is, and removed by the door itself once git has taken it.
    fn sync_bundle_path(&self) -> PathBuf {
        let name = self
            .project
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "copy".into());
        self.project.with_file_name(format!("{name}.sync.bundle"))
    }

    /// The door a session in the guest calls to put its commits in the host worktree NOW, so a
    /// check that reads that worktree can judge them while the VM is still up instead of after
    /// it stops. The carriage is [`Self::rescue`]'s — the guest stages its branch as a bundle, the
    /// bundle comes out over `firecode in`, git on this box fetches it — and no network at either
    /// end. The one rule the rescue has no need of is the point of the door: the host's branch
    /// moves only by fast-forward. A host branch that moved is refused with its own two tips and
    /// left exactly as it was; nothing here is merged, rebased or overwritten.
    pub fn carry_branch_out(&self) -> Result<keep::Synced, String> {
        if self.mounted {
            return Err(format!(
                "{} is mounted into the guest read-write, so the commits are already in the tree \
                 a check reads; nothing was carried",
                self.source.display()
            ));
        }
        if let Some(name) = &self.pool {
            return Err(format!(
                "this session runs in the pooled VM `{name}`: its tree is the pool's, not a copy \
                 of a host worktree; nothing was carried"
            ));
        }
        if !self.owns {
            return Err(
                "this session runs in its parent's VM, in a copy that its parent's own close \
                 delivers; nothing was carried"
                    .to_string(),
            );
        }
        let staged = keep::guest_sync_bundle(&self.project);
        let (bytes, code) = self
            .guest(&keep::guest_branch_bundle(
                &shell_quote(&self.project.display().to_string()),
                self.base.as_deref(),
                &staged,
            ))
            .map_err(|e| format!("the guest did not answer: {e}"))?;
        let said = String::from_utf8_lossy(&bytes).into_owned();
        let Some(g) = said.lines().find_map(keep::parse_branch) else {
            let why = said.trim();
            return Err(format!(
                "the guest could not stage its branch: {} (exit {code})",
                if why.is_empty() {
                    "it gave no reason"
                } else {
                    why
                }
            ));
        };
        let source = self.source.as_path();
        let host_branch =
            keep::git_said(source, &["symbolic-ref", "--short", "HEAD"]).map_err(|e| {
                format!(
                    "the host worktree {} has no branch a fast-forward could move ({e}); nothing \
                     was carried",
                    source.display()
                )
            })?;
        let from = keep::git_head(source).ok_or_else(|| {
            format!(
                "the host worktree {} has no commit to fast-forward from; nothing was carried",
                source.display()
            )
        })?;
        if g.branch != host_branch {
            return Err(format!(
                "the guest's HEAD is on `{}` and the host worktree is on `{}`: the door carries \
                 only the branch the copy was cut on. Switch the guest back to it, or take the \
                 work by hand; nothing was carried.",
                g.branch, host_branch
            ));
        }
        // The cheap answer first, with no bytes moved: a host that already holds the guest's tip
        // needs nothing, whether it sits exactly there or has run on past it.
        if keep::git_yes(
            source,
            &["cat-file", "-e", &format!("{}^{{commit}}", g.head)],
        ) && keep::git_yes(source, &["merge-base", "--is-ancestor", &g.head, &from])
        {
            return Ok(keep::Synced {
                branch: g.branch,
                worktree: self.source.clone(),
                from: from.clone(),
                to: from,
                commits: 0,
                dirty: g.dirty,
            });
        }
        let Some(size) = g.bundle else {
            return Err(format!(
                "the guest's branch is still at the commit this copy was made at ({}) and the \
                 host branch `{host_branch}` no longer holds it: the host moved, and there is \
                 nothing to carry",
                self.base.as_deref().map(keep::short).unwrap_or("the base")
            ));
        };
        if size > keep::MAX_BUNDLE {
            return Err(format!(
                "the branch is a bundle of {}, over the {} that is read out of a guest",
                human(size),
                human(keep::MAX_BUNDLE)
            ));
        }
        let bundle = self.sync_bundle_path();
        let taken = match self.read(&staged) {
            Ok(bytes) => std::fs::write(&bundle, &bytes)
                .map_err(|e| format!("{}: {e}", bundle.display()))
                .and_then(|()| self.take_sync(&bundle, &host_branch, &from)),
            Err(e) => Err(format!("reading the bundle out of the guest: {e}")),
        };
        // The bundle is a step and not a record: by now the commits are in the host's own object
        // database, or they are nowhere this door put them.
        let _ = std::fs::remove_file(&bundle);
        let to = taken?;
        let commits = keep::git_said(source, &["rev-list", "--count", &format!("{from}..{to}")])
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        Ok(keep::Synced {
            branch: g.branch,
            worktree: self.source.clone(),
            from,
            to,
            commits,
            dirty: g.dirty,
        })
    }

    /// Fetch the branch out of `bundle` into a ref of the harness's own, prove the host's tip is
    /// in its history, and take it with `--ff-only` so the worktree's files move with the branch
    /// and no commit is made. Every refusal is git's own sentence; the staging ref goes either
    /// way, so a door call that refused leaves nothing behind for the next one to trip over.
    fn take_sync(&self, bundle: &Path, host_branch: &str, from: &str) -> Result<String, String> {
        let source = self.source.as_path();
        let want = format!("refs/heads/{host_branch}");
        let taken = (|| -> Result<String, String> {
            let (incoming, head_ref) = keep::bundle_head(bundle).ok_or_else(|| {
                format!(
                    "{} came out of the guest with no ref in it",
                    bundle.display()
                )
            })?;
            // The bundle's own ref name, not what the guest echoed: the fetch can only ever
            // target the branch the host worktree is on, whatever the line said.
            if head_ref != want {
                return Err(format!(
                    "the bundle carries `{head_ref}`, not the host worktree's `{want}` (it came \
                     out as {incoming}); nothing was carried"
                ));
            }
            keep::git_said(
                source,
                &[
                    "fetch",
                    "-q",
                    "--no-tags",
                    &bundle.display().to_string(),
                    &format!("+{want}:{}", keep::SYNC_REF),
                ],
            )?;
            let to = keep::git_said(source, &["rev-parse", keep::SYNC_REF])?;
            if !keep::git_yes(source, &["merge-base", "--is-ancestor", from, &to]) {
                return Err(format!(
                    "the host branch `{host_branch}` moved: {} is not an ancestor of the guest's \
                     {}, so a fast-forward would drop the host's own commits. Nothing was \
                     carried; reconcile the two by hand.",
                    keep::short(from),
                    keep::short(&to)
                ));
            }
            keep::git_said(source, &["merge", "--ff-only", &to])?;
            keep::git_said(source, &["rev-parse", "HEAD"])
        })();
        let _ = keep::git_said(source, &["update-ref", "-d", keep::SYNC_REF]);
        taken
    }

    /// A delivered tree that has the guest's HEAD holds what the bundle holds, short of a dirty
    /// tree, which the copy-out delivers as files.
    fn drop_rescue_held_by(&self, landed: &Path) {
        let mut g = self.rescued.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Ok(r)) = g.as_ref()
            && keep::git_head(landed).as_deref() == Some(r.head.as_str())
        {
            let _ = std::fs::remove_file(&r.bundle);
            *g = None;
        }
    }

    /// What close says about work carried out of the guest that the copy-out did not deliver.
    fn rescue_sentence(&self) -> Option<String> {
        let g = self.rescued.lock().unwrap_or_else(|e| e.into_inner());
        Some(match g.as_ref()? {
            Ok(r) => format!(
                "Before the VM went down the guest held {} past {}. firecode's copy-out did not \
                 deliver them, so they were saved to {}: {}",
                r.what(),
                self.base
                    .as_deref()
                    .map(|b| b.get(..12).unwrap_or(b))
                    .unwrap_or("the base"),
                r.bundle.display(),
                r.fetch_line()
            ),
            Err(why) => format!(
                "The guest's work could not be carried out before the VM went down ({why}); \
                 firecode's copy-out is the only record of it"
            ),
        })
    }
}

impl Drop for FirecodeBackend {
    fn drop(&mut self) {
        self.down();
    }
}

/// The shell step that gives a staged file the mode of the file it replaces, before the rename:
/// a write is a new inode, and without this an edited script came back without its `x` bit.
/// A target that does not exist yet keeps the staged file's own mode.
///
/// The mode is READ and then applied, because `chmod --reference` is GNU's flag and a Mac's `chmod`
/// has none. The two `stat` spellings are tried in turn, GNU's `-c %a` first and a Mac's `-f %Lp`
/// second: a Mac's `stat` has no `-c` and fails, while GNU's `-f` means "the filesystem" and does
/// NOT fail - so the order is what makes the fallback work.
fn keep_mode(staged: &str, target: &str) -> String {
    format!(
        "{{ [ ! -e {t} ] || chmod \"$(stat -c %a {t} 2>/dev/null || stat -f %Lp {t})\" {s}; }} && ",
        t = shell_quote(target),
        s = shell_quote(staged)
    )
}

impl ExecBackend for FirecodeBackend {
    fn run(&self, cmd: &Command) -> Result<Output, BackendError> {
        if self.processes.is_none() {
            return Err(BackendError::Unsupported(
                "this subagent was downgraded to no exec, so nothing runs in its VM",
            ));
        }
        let joined = cmd
            .argv
            .iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ");
        // A secret's value cannot travel here: `firecode in` takes one command string, so the only
        // way in is the argv this box's own `ps` reads. Refused with the variable named instead.
        let secrets = secret_names_in_a_guest(&self.env_secrets, &cmd.env);
        if !secrets.is_empty() {
            return Err(BackendError::Io(format!(
                "`{}` cannot reach a command in this firecode VM: `firecode in` carries one \
                 command string and no descriptor, so the value would have to go on an argv this \
                 box reads with `ps`. Nothing was run.",
                secrets.join("`, `")
            )));
        }
        let env_prefix = guest_env_prefix(&self.env, &cmd.env);
        let cwd = self.guest_path(&cmd.cwd);
        // A command the model asked for keeps its own deadline ([`GUEST_COMMAND_TIMEOUT`], the
        // `bash` tool's ceiling): this bound is a backstop for a lost reply, not a second opinion
        // about how long a build takes.
        let (bytes, exit) = self.guest_within(
            &cwd,
            &format!("{env_prefix}{joined}"),
            GUEST_COMMAND_TIMEOUT,
        )?;
        Ok(Output {
            stdout: bytes,
            stderr: Vec::new(),
            exit,
        })
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
        let gp = self.guest_path(path);
        let q = shell_quote(&gp.display().to_string());
        let (bytes, exit) = self.guest(&format!(
            "if [ -d {q} ]; then echo __DIR__; exit 21; fi; base64 -w0 < {q}"
        ))?;
        match exit {
            0 => decode_base64(&bytes).map_err(|e| BackendError::Io(format!("{path}: {e}"))),
            21 => Err(BackendError::IsADirectory(path.to_string())),
            _ => Err(BackendError::NotFound(path.to_string())),
        }
    }

    /// One `firecode in` for a page of files, not one per file: a repo-wide `grep` was a stream of
    /// single-file reads at about half a second apiece, so a few hundred files meant minutes with
    /// no tool result. [`batched_read_command`] prints each file behind a marker base64 cannot make.
    fn read_many(
        &self,
        paths: &[&str],
    ) -> Result<Vec<Result<Vec<u8>, BackendError>>, BackendError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let guest: Vec<String> = paths
            .iter()
            .map(|p| self.guest_path(p).display().to_string())
            .collect();
        let asked: Vec<&str> = guest.iter().map(|s| s.as_str()).collect();
        let (bytes, exit) = self.guest(&batched_read_command(&asked))?;
        if exit != 0 {
            // The channel, not a file: the caller falls back to `read` per path.
            return Err(BackendError::Io(format!(
                "reading {} file(s) in the VM: exit {exit}: {}",
                paths.len(),
                String::from_utf8_lossy(&bytes).trim()
            )));
        }
        parse_batched_reads(&bytes, paths)
    }

    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), BackendError> {
        if !self.writable {
            return Err(BackendError::Unsupported(
                "this subagent was downgraded to no write; nothing in its VM changed",
            ));
        }
        let gp = self.guest_path(path);
        let dir = gp
            .parent()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "/".into());
        let tmp = format!("{}.letibot-{}", gp.display(), std::process::id());
        // Small files go inline, base64 in the command; large ones through `cp`
        // into the temp name. Either way the final step is one rename.
        if bytes.len() <= INLINE_WRITE_BYTES {
            let b64 = encode_base64(bytes);
            let (out, exit) = self.guest(&format!(
                "mkdir -p {} && printf %s {} | base64 -d > {} && {}mv -f {} {}",
                shell_quote(&dir),
                shell_quote(&b64),
                shell_quote(&tmp),
                keep_mode(&tmp, &gp.display().to_string()),
                shell_quote(&tmp),
                shell_quote(&gp.display().to_string())
            ))?;
            if exit != 0 {
                return Err(BackendError::Io(format!(
                    "writing {path} in the VM: {}",
                    String::from_utf8_lossy(&out).trim()
                )));
            }
            return Ok(());
        }
        let staged = std::env::temp_dir().join(format!(
            "letibot-fc-{}-{}",
            std::process::id(),
            Path::new(&tmp)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        ));
        std::fs::write(&staged, bytes).map_err(|e| BackendError::Io(e.to_string()))?;
        let (out, exit) = self.guest(&format!("mkdir -p {}", shell_quote(&dir)))?;
        if exit != 0 {
            let _ = std::fs::remove_file(&staged);
            return Err(BackendError::Io(String::from_utf8_lossy(&out).into_owned()));
        }
        // `--project`, always: without it `cp` asks which VM the moment a second one is up. Bounded
        // like every other client call, because a `cp` whose reply is lost is a write nobody can
        // tell the state of.
        let cp = match crate::rpc::run_bounded(
            &self.bin,
            &[
                "cp".to_string(),
                "--project".to_string(),
                self.project.display().to_string(),
                staged.display().to_string(),
                format!("vm:{dir}/"),
            ],
            CLIENT_TIMEOUT,
        ) {
            crate::rpc::Ended::Answered(out) => out,
            crate::rpc::Ended::TimedOut => {
                let _ = std::fs::remove_file(&staged);
                return Err(BackendError::Io(format!(
                    "`firecode cp` of {path} into the VM did not answer within {} s: it was killed \
                     together with everything it had started. The file may have arrived and may \
                     not have; nothing was renamed into place, so the path in the VM is either as \
                     it was or missing — read it before writing it again",
                    CLIENT_TIMEOUT.as_secs()
                )));
            }
            crate::rpc::Ended::Unstartable(why) => {
                let _ = std::fs::remove_file(&staged);
                return Err(BackendError::Io(format!("firecode cp: {why}")));
            }
        };
        let _ = std::fs::remove_file(&staged);
        if !cp.status.success() {
            return Err(BackendError::Io(format!(
                "firecode cp into the VM: {}",
                String::from_utf8_lossy(&cp.stderr).trim()
            )));
        }
        let staged_name = Path::new(&staged)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (out, exit) = self.guest(&format!(
            "{}mv -f {} {}",
            keep_mode(&format!("{dir}/{staged_name}"), &gp.display().to_string()),
            shell_quote(&format!("{dir}/{staged_name}")),
            shell_quote(&gp.display().to_string())
        ))?;
        if exit != 0 {
            return Err(BackendError::Io(String::from_utf8_lossy(&out).into_owned()));
        }
        Ok(())
    }

    fn processes(&self) -> Option<&dyn crate::exec::ProcessHost> {
        self.processes
            .as_deref()
            .map(|p| p as &dyn crate::exec::ProcessHost)
    }

    /// The same host, owned, which the daemon's job watcher holds so a background job in the VM is
    /// seen to settle between turns. Without it the harness built no watcher, and a finished job
    /// sat `running` until somebody typed.
    fn processes_arc(&self) -> Option<Arc<dyn crate::exec::ProcessHost>> {
        self.processes
            .clone()
            .map(|p| p as Arc<dyn crate::exec::ProcessHost>)
    }

    /// A session that ran no turn: down with `--discard`, and nothing copied back.
    fn discard(&self) -> Option<String> {
        self.abandon()
    }

    /// The copy-out now, for the session that wants its commits checked before its VM ends.
    fn sync_out(&self) -> Option<Result<keep::Synced, String>> {
        Some(self.carry_branch_out())
    }

    fn close(&self) -> Option<String> {
        let pooled = self.pool.clone();
        self.down();
        // A VM taken from the pool: its tree is firecode's and stays there, so the sentence is
        // about the VM rather than about work that was copied out.
        if let Some(name) = pooled {
            return Some(format!(
                "this reviewer ran in the pooled VM `{name}`, which went back to the pool asleep. \
                 Its tree is the pool's, so nothing was copied out; the verdict is the work"
            ));
        }
        // In a VM this session did not start: nothing is brought down, nothing is copied out.
        // Not the "neither a result directory ... appeared" wording, which is about
        // a copy-out this session was never going to see.
        if !self.owns {
            return Some(if self.mounted {
                format!(
                    "the session ran in a VM it joined (run {}), with {} mounted read-write: \
                     everything it did is already there. The VM stays up for the session that \
                     started it",
                    self.joined.as_deref().unwrap_or(&self.run),
                    self.project.display()
                )
            } else {
                format!(
                    "the subagent ran in its parent's VM, in {}: its work is in that tree and \
                     comes out when the parent's VM does",
                    self.project.display()
                )
            });
        }
        // Said as what happened to the work, not as the VM's state: "the VM is
        // down" was read by the first model to see it as "the placement failed".
        let work = match self.landed() {
            Some(p) if self.mount_rw => format!(
                "the session's VM finished normally. It worked in {} itself - mounted \
                 read-write, not copied - so every edit, worktree and commit it made is already \
                 there. Nothing was copied",
                p.display()
            ),
            Some(p) if self.mounted => format!(
                "the subagent's VM finished normally. It worked in the worktree {} itself - \
                 mounted, not copied - so its edits are there and its commits are on that \
                 worktree's branch (`git -C {} log`). Nothing was copied",
                p.display(),
                p.display()
            ),
            Some(p) => format!(
                "the subagent's VM finished normally. Everything it wrote is in {} — a copy \
                 of {} as the guest left it. Nothing was applied to the source tree: diff \
                 it and take what you want",
                p.display(),
                self.source.display()
            ),
            None => match self.copy_out() {
                // Not "nothing appeared within 10 s", which
                // was false for both: a failed copy-out is the one case where the copy below is
                // the ONLY place the work is, and a pending one is work still arriving.
                Some(r) if r.starts_with("failed") => format!(
                    "the subagent's VM stopped, but firecode's copy-out {r}. The copy the VM was \
                     booted on is kept at {}, and it is now the only place the work is — read it \
                     from there",
                    self.project.display()
                ),
                Some(r) if r == "pending" => format!(
                    "the subagent's VM stopped and firecode is still copying its work out after \
                     {} s. It is not lost: when the copy finishes, `{}` will say `done <path>`, \
                     and the path is where the work is",
                    COPY_OUT_CAP.as_secs(),
                    self.run_dir()
                        .map(|d| d.join("copy_out").display().to_string())
                        .unwrap_or_else(|| "firecode's runs/<run>/copy_out".into())
                ),
                Some(r) if r == "none" && self.rescued_work() => format!(
                    "the subagent's VM stopped and firecode recorded that it changed nothing in \
                     its copy of {}, which is wrong: the guest held work when it went down",
                    self.source.display()
                ),
                Some(r) if r == "none" => format!(
                    "the subagent's VM finished normally and changed nothing in its copy of {}, \
                     so firecode wrote no result directory",
                    self.source.display()
                ),
                _ if self.run_finished() => format!(
                    "the subagent's VM finished normally and changed nothing in its copy of {}, \
                     so firecode wrote no result directory",
                    self.source.display()
                ),
                _ => format!(
                    "the subagent's VM was brought down, but neither a result directory beside \
                     {} nor firecode's record of the run appeared within {} s; the run's console \
                     log under firecode's runs directory is the place to look",
                    self.project.display(),
                    LEGACY_WAIT.as_secs()
                ),
            },
        };
        let mut work = work;
        if let Some(r) = self.rescue_sentence() {
            work = format!("{work}.\n\n{r}");
        }
        if let Some(why) = self.kept.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            work = format!(
                "{work}.\n\nThe copy at {} was kept, not removed: {why}",
                self.project.display()
            );
        }
        Some(match self.verdict() {
            Some(v) => format!("{work}.\n\n{v}"),
            None => work,
        })
    }

    fn is_writable(&self) -> bool {
        self.writable
    }

    fn list(&self, path: &str) -> Result<Vec<DirEntry>, BackendError> {
        let gp = self.guest_path(path);
        let q = shell_quote(&gp.display().to_string());
        let (bytes, exit) = self.guest(&format!(
            "if [ ! -e {q} ]; then exit 22; fi; if [ ! -d {q} ]; then exit 23; fi; \
             find {q} -mindepth 1 -maxdepth 1 -printf '%y\\t%s\\t%f\\n'"
        ))?;
        match exit {
            0 => {}
            22 => return Err(BackendError::NotFound(path.to_string())),
            23 => return Err(BackendError::NotADirectory(path.to_string())),
            _ => {
                return Err(BackendError::Io(
                    String::from_utf8_lossy(&bytes).into_owned(),
                ));
            }
        }
        let mut out = Vec::new();
        for line in String::from_utf8_lossy(&bytes).lines() {
            let mut parts = line.splitn(3, '\t');
            let (Some(kind), Some(size), Some(name)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            out.push(DirEntry {
                path: gp.join(name).display().to_string(),
                name: name.to_string(),
                is_dir: kind == "d",
                bytes: size.parse().unwrap_or(0),
                // `find -printf` here carries no time, and asking for one per entry would be a
                // second round trip for an age nobody reads.
                modified: None,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// One `find` for the whole tree, not one `list` per directory: `list` here is one vsock round
    /// trip, so a walk of 122 directories was most of a session's boot-to-answer. The listing is
    /// put back into the order the loop would have produced, so no tool can tell which ran.
    fn list_tree(
        &self,
        root: &str,
        limit: usize,
        skip: &dyn Fn(&DirEntry) -> bool,
    ) -> Result<(Vec<DirEntry>, bool), BackendError> {
        let gp = self.guest_path(root);
        let q = shell_quote(&gp.display().to_string());
        let (bytes, exit) = self.guest(&format!(
            "if [ ! -e {q} ]; then exit 22; fi; if [ ! -d {q} ]; then exit 23; fi; \
             find {q} -mindepth 1 -printf '%y\\t%s\\t%p\\n'"
        ))?;
        match exit {
            22 => return Err(BackendError::NotFound(root.to_string())),
            23 => return Err(BackendError::NotADirectory(root.to_string())),
            // Any other status is `find` complaining on the merged stream about a subtree it could
            // not read, after printing what it could. The bytes are parsed anyway: one unreadable
            // directory is not a reason to answer "no files", which an error here would become.
            _ => {}
        }
        Ok(tree_in_walk_order(
            &bytes,
            &gp.display().to_string(),
            limit,
            skip,
        ))
    }

    fn stat(&self, path: &str) -> Option<DirEntry> {
        let gp = self.guest_path(path);
        let q = shell_quote(&gp.display().to_string());
        let (bytes, exit) = self.guest(&format!("stat --printf '%F\\t%s' {q}")).ok()?;
        if exit != 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&bytes);
        let (kind, size) = text.trim().split_once('\t')?;
        Some(DirEntry {
            path: gp.display().to_string(),
            name: gp
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            is_dir: kind == "directory",
            bytes: size.parse().unwrap_or(0),
            // The guest's `stat` is asked for the kind and the size only, so there is no time to
            // report rather than a zero to mistake for one.
            modified: None,
        })
    }

    /// The machine the tools run on, spelled the way [`SshBackend`](crate::remote::SshBackend)
    /// spells a VM placement: a firecode session is a placement too, and the process
    /// tools route through the label rather than read this box's table for a session that works
    /// in a guest. The VM's own name is firecode's: the pooled VM's by name when there is one,
    /// the run's id otherwise - what `firecode ls` lists it under.
    fn host_label(&self) -> Option<String> {
        let name = self
            .pool
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.run.clone());
        Some(format!(
            "{} in a firecode VM",
            if name.is_empty() { "?" } else { &name }
        ))
    }

    fn describe(&self) -> String {
        if self.mount_rw {
            return format!(
                "firecode VM (run {}{}) with {} mounted read-write: every repository in it can be \
                 read and changed, new worktrees beside a repository included, and all of it \
                 lands on the host as it is made.{} Apart from the project and what is named \
                 there, no other file, process or device of this box is reachable. Everything is \
                 allowed inside{}",
                if self.run.is_empty() { "?" } else { &self.run },
                if self.joined.is_some() {
                    ", joined - started by another session"
                } else {
                    ""
                },
                self.project.display(),
                dep_sources_disclosure(&self.dep_sources),
                if self.processes.is_some() {
                    ", exec through `firecode in`"
                } else {
                    ", NO exec (downgraded)"
                },
            );
        }
        if self.mounted {
            return format!(
                "firecode VM (run {}) with the worktree {} mounted read-write: edits land in it \
                 as they are made, and commits go to its branch in the real repository. The \
                 main checkout is mounted read-only, the repository's .git read-write.{} Apart \
                 from the project and what is named there, no other file, process or device of \
                 this box is reachable. {}{}",
                if self.run.is_empty() { "?" } else { &self.run },
                self.project.display(),
                dep_sources_disclosure(&self.dep_sources),
                if self.writable {
                    "Writable"
                } else {
                    "READ-ONLY (downgraded)"
                },
                if self.processes.is_some() {
                    ", exec through `firecode in`"
                } else {
                    ", NO exec (downgraded)"
                },
            );
        }
        format!(
            "firecode VM (run {}) holding a copy of {} at {}: the VM is the boundary, and the \
             guest holds that project.{} Apart from the project and what is named there, no \
             other file, process or device of this box is reachable; the network is the guest's. \
             {}{}. Files are the guest's and reach the host as a sibling of the copy at \
             down",
            if self.run.is_empty() { "?" } else { &self.run },
            self.source.display(),
            self.project.display(),
            dep_sources_disclosure(&self.dep_sources),
            if self.writable {
                "writable"
            } else {
                "READ-ONLY (downgraded)"
            },
            if self.processes.is_some() {
                ", exec through `firecode in`"
            } else {
                ", NO exec (downgraded)"
            },
        ) + &self
            .layers
            .as_deref()
            .map(|l| format!(". {l}"))
            .unwrap_or_default()
            + &self
                .boot
                .as_deref()
                .map(|l| format!(". {l}"))
                .unwrap_or_default()
    }
}

/// How long `down` waits on a copy-out firecode says is still `pending`. Long, because the
/// work is in it; bounded, because a teardown that never returns holds the daemon's worker.
const COPY_OUT_CAP: std::time::Duration = std::time::Duration::from_secs(600);
/// The floor of the wall clock on the tree copy a VM is booted on, and the rate each GiB above it
/// adds. Not a budget for the work - a big tree takes as long as it takes - but the point past which
/// rsync is a lost stream rather than a copy, and it follows the tree because a fixed clock kills a
/// slow disk's copy for being slow: a 1 GiB repository gets 30 minutes and the 8 GiB ceiling gets 65.
/// See [`copy_bound`].
const COPY_FLOOR: std::time::Duration = std::time::Duration::from_secs(1500);
const COPY_PER_GIB: std::time::Duration = std::time::Duration::from_secs(300);
/// The wait for a firecode that keeps no copy-out record: the sibling, or the run's record.
const LEGACY_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The wall clock a tree of `size` bytes gets to be copied: the floor plus a rate per GiB, rounded up,
/// so the bound is a function of the work and a reader can say what it is and why. The dry run has
/// already weighed the tree, which is what makes a number that means something possible.
fn copy_bound(size: u64) -> std::time::Duration {
    const GIB: u64 = 1024 * 1024 * 1024;
    let gibs = size.div_ceil(GIB) as u32;
    COPY_FLOOR + COPY_PER_GIB * gibs
}

/// How long one control command in the guest gets before `firecode in` is killed: not a budget for
/// work, which is milliseconds, but the point past which the only explanation is a lost reply,
/// because `firecode in` has no `--timeout` of its own and `vsock-exec.py` blocks in `recv`.
pub const GUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a command the model asked for gets: ten minutes, `bash`'s own ceiling for a foreground
/// call. A backstop for a lost reply, not a tighter deadline on real work, so a command that needs
/// longer is one to run with `background: true`.
pub const GUEST_COMMAND_TIMEOUT: Duration = Duration::from_secs(600);

/// The wall clock on a client verb that is not a boot and not a command in the guest (`info`,
/// `down`, `cp`): each is a local client waiting on a reply, and one that never answers is a
/// placement or a teardown held for ever.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(120);

/// The wall clock on `layer inherit`, which may carry a toolchain layer across: five minutes, and
/// a timeout is not fatal - a copy with no inherited layer still boots on its base image, and
/// [`ExecBackend::describe`] says so.
const LAYER_TIMEOUT: Duration = Duration::from_secs(300);

/// What a guest call that lost its reply says: what happened, that the outcome is unknown, and
/// which retry is safe. It never quotes the command, which may carry a file's bytes or a long path.
fn guest_lost_its_reply(cwd: &Path, within: Duration) -> String {
    format!(
        "the guest did not answer within {} s, so `firecode in` was killed together with \
         everything it had started — nothing of it is running in the VM now. The command may have \
         run and may not have: a reply lost on the vsock looks exactly like this, and it is not a \
         refusal. Retrying is safe for a read (`read`, `list`, `glob`, `grep`); a command that \
         changes something may already have changed it, so look at the state before running it \
         again. (in {})",
        within.as_secs(),
        cwd.display()
    )
}

/// Inline writes up to this many bytes ride in the command; larger go through `cp`.
const INLINE_WRITE_BYTES: usize = 48 * 1024;

/// The entries in a `find -printf '%y\t%s\t%p\n'` listing, in the order the per-directory loop
/// would have produced them, because a listing in `find`'s order would reorder a model's answer
/// with nothing saying why. `skip` is tested before descent, as the loop tests it.
pub(crate) fn tree_in_walk_order(
    listing: &[u8],
    root: &str,
    limit: usize,
    skip: &dyn Fn(&DirEntry) -> bool,
) -> (Vec<DirEntry>, bool) {
    let mut by_parent: std::collections::HashMap<String, Vec<DirEntry>> =
        std::collections::HashMap::new();
    for line in String::from_utf8_lossy(listing).lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(kind), Some(size), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            // Not a listing line. `firecode in` merges the guest's stderr into the
            // same stream, so `find`'s own complaints arrive here too, and a line
            // with no tab is not an entry.
            continue;
        };
        by_parent
            .entry(parent_of(path).to_string())
            .or_default()
            .push(DirEntry {
                path: path.to_string(),
                name: path.rsplit('/').next().unwrap_or(path).to_string(),
                is_dir: kind == "d",
                bytes: size.parse().unwrap_or(0),
                // The walk carries no times: `find -printf '%y\t%s\t%p'` was chosen for one round
                // trip over a 122-directory tree, and a time per entry would not be one.
                modified: None,
            });
    }

    let mut out = Vec::new();
    let mut truncated = false;
    let mut queue = std::collections::VecDeque::from([find_root(root).to_string()]);
    while let Some(dir) = queue.pop_front() {
        let Some(mut children) = by_parent.remove(&dir) else {
            continue;
        };
        children.sort_by(|a, b| a.name.cmp(&b.name));
        for e in children {
            if skip(&e) {
                continue;
            }
            if out.len() >= limit {
                truncated = true;
                return (out, truncated);
            }
            if e.is_dir {
                queue.push_back(e.path.clone());
            }
            out.push(e);
        }
    }
    (out, truncated)
}

/// The root as `find` echoes it back in `%p`: `find` drops a single trailing separator from every
/// printed path and keeps a doubled one, and `Path::join` appends the same way. Getting this wrong
/// is silent: every entry would be filed under a parent the walk never visits.
fn find_root(root: &str) -> &str {
    match root.len() {
        0 | 1 => root,
        n if root.ends_with('/') && !root[..n - 1].ends_with('/') => &root[..n - 1],
        _ => root,
    }
}

/// The directory part of a path `find` printed: `path` is `parent` + `name`, with a
/// separator added only when the parent did not already end in one.
fn parent_of(path: &str) -> &str {
    match path.rfind('/') {
        None => "",
        Some(0) => "/",
        Some(i) if path.as_bytes()[i - 1] == b'/' => &path[..i + 1],
        Some(i) => &path[..i],
    }
}

/// The byte that opens each file's slot in [`batched_read_command`]'s stream. ASCII `RS`, safe for
/// one reason: every byte up to the next one is base64, whose alphabet cannot produce the marker,
/// so a file containing it (or NUL, or a newline) cannot be mistaken for a boundary.
const READ_MARK: u8 = 0x1e;

/// One guest command that prints N files, the shape [`parse_batched_reads`] reads back: per file
/// `0x1e`, a header, a newline, base64 on one line - or `d` directory, `-` missing, `!` unreadable.
/// Portable so a test's `/bin/sh` matches a Linux guest; the length is trimmed as BSD `wc` pads.
pub(crate) fn batched_read_command(paths: &[&str]) -> String {
    let list = paths
        .iter()
        .map(|p| shell_quote(p))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "for f in {list}; do \
           if [ -d \"$f\" ]; then printf '\\036d\\n'; continue; fi; \
           if [ ! -e \"$f\" ]; then printf '\\036-\\n'; continue; fi; \
           n=$(wc -c < \"$f\" 2>/dev/null | tr -d '[:space:]') || n=; \
           case \"$n\" in ''|*[!0-9]*) printf '\\036!\\n'; continue ;; esac; \
           printf '\\036%s\\n' \"$n\"; \
           base64 < \"$f\" 2>/dev/null | tr -d '\\n'; \
           printf '\\n'; \
         done"
    )
}

/// [`batched_read_command`]'s stream, back into one answer per path, in order: each slot is what
/// [`ExecBackend::read`] would have answered, and a stream that does not account for exactly one
/// slot per path is an error for the CALL, which is the caller's signal to fall back.
pub(crate) fn parse_batched_reads(
    stream: &[u8],
    paths: &[&str],
) -> Result<Vec<Result<Vec<u8>, BackendError>>, BackendError> {
    // Everything before the first marker is the run-up, not a slot.
    let mut slots = stream.split(|b| *b == READ_MARK);
    slots.next();
    let slots: Vec<&[u8]> = slots.collect();
    if slots.len() != paths.len() {
        return Err(BackendError::Io(format!(
            "the VM answered {} file(s) for {} path(s)",
            slots.len(),
            paths.len()
        )));
    }
    let mut out = Vec::with_capacity(paths.len());
    for (slot, path) in slots.iter().zip(paths) {
        let (header, body) = match slot.iter().position(|b| *b == b'\n') {
            Some(nl) => (&slot[..nl], &slot[nl + 1..]),
            None => (&slot[..], &[][..]),
        };
        let header = String::from_utf8_lossy(header);
        let header = header.trim();
        out.push(match header {
            "d" => Err(BackendError::IsADirectory(path.to_string())),
            "-" => Err(BackendError::NotFound(path.to_string())),
            // There and unreadable. `NotFound` reads as *it is not there*, which is how a corpus
            // with one unreadable note was answered as a whole one.
            "!" => Err(BackendError::Io(format!(
                "{path}: it is there and could not be read"
            ))),
            said => match said.parse::<usize>() {
                Ok(len) => match decode_base64(body) {
                    // The length is the check that the slot is whole: a short body is a
                    // truncated read, and reporting it as the file's bytes would put a
                    // half file in front of the matcher.
                    Ok(b) if b.len() == len => Ok(b),
                    Ok(b) => Err(BackendError::Io(format!(
                        "{path}: read {} of {len} byte(s)",
                        b.len()
                    ))),
                    Err(e) => Err(BackendError::Io(format!("{path}: {e}"))),
                },
                Err(_) => Err(BackendError::Io(format!(
                    "{path}: the VM said {said:?} where a length belongs"
                ))),
            },
        });
    }
    Ok(out)
}

fn run_id(bin: &Path, project: &Path) -> Option<String> {
    // Bounded ([`CLIENT_TIMEOUT`]): a client call that never answers must not hold a placement.
    let out = match crate::rpc::run_bounded(
        bin,
        &[
            "info".to_string(),
            "--project".to_string(),
            project.display().to_string(),
            "--json".to_string(),
        ],
        CLIENT_TIMEOUT,
    ) {
        crate::rpc::Ended::Answered(out) => out,
        _ => return None,
    };
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v.get("run")
        .or_else(|| v.get("FIRECODE_RUN"))
        .and_then(|r| r.as_str())
        .map(String::from)
}

/// `P-<stamp>` directories beside `P`.
fn siblings(project: &Path) -> Vec<PathBuf> {
    let Some(parent) = project.parent() else {
        return Vec::new();
    };
    let Some(name) = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
    else {
        return Vec::new();
    };
    let prefix = format!("{name}-");
    std::fs::read_dir(parent)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_dir()
                        && p.file_name()
                            .map(|n| n.to_string_lossy().starts_with(&prefix))
                            .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Copy a tree, skipping `exclude` (relative to `from`), with symlinks as links and `.git` copied
/// so the guest can commit and diff.
/// The rsync invocation both passes share, with unanchored excludes so `target` matches at any depth.
fn rsync_cmd(from: &Path, to: &Path, exclude: &[String]) -> std::process::Command {
    let mut cmd = std::process::Command::new("rsync");
    cmd.arg("-a");
    for e in exclude {
        cmd.arg("--exclude").arg(e.trim_start_matches('/'));
    }
    cmd.arg(format!("{}/", from.display())).arg(to);
    cmd.stdin(Stdio::null());
    cmd
}

/// What the copy would weigh, from `rsync --dry-run --stats`: the "Total file
/// size" line, digits only, so a locale that groups thousands does not matter.
fn measure_copy(from: &Path, to: &Path, exclude: &[String]) -> Result<u64, BackendError> {
    let out = rsync_cmd(from, to, exclude)
        .arg("--dry-run")
        .arg("--stats")
        .output()
        .map_err(|e| {
            BackendError::Io(format!(
                "rsync: {e} (rsync is required to copy the tree a VM is booted on)"
            ))
        })?;
    if !out.status.success() {
        return Err(BackendError::Io(format!(
            "measuring {}: {}",
            from.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("Total file size:"))
        .map(|rest| {
            rest.chars()
                .filter(char::is_ascii_digit)
                .collect::<String>()
        })
        .and_then(|d| d.parse().ok())
        .ok_or_else(|| BackendError::Io("rsync --stats printed no `Total file size` line".into()))
}

fn human(bytes: u64) -> String {
    const G: f64 = 1024.0 * 1024.0 * 1024.0;
    const M: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= G {
        format!("{:.1} GiB", b / G)
    } else if b >= M {
        format!("{:.0} MiB", b / M)
    } else {
        format!("{bytes} bytes")
    }
}

/// Copy `from` under `to`, after measuring it and refusing by size: the failure this guards is not
/// an error rsync reports, because a copy that succeeds after ten minutes and 112 GB is a success.
///
/// `stop` ends it where it is: rsync is polled, not waited on, so a `job_kill` that lands on this
/// spawn does not have to sit out five gigabytes before anything happens.
fn copy_tree(
    from: &Path,
    to: &Path,
    exclude: &[String],
    max: u64,
    stop: &crate::builtins::task::Stop,
) -> Result<(), BackendError> {
    if !from.is_dir() {
        return Err(BackendError::NotADirectory(from.display().to_string()));
    }
    // A stop that is already in copies nothing, and does not even MEASURE the tree: the walk is a
    // read of every file, which is work for a spawn nobody wants.
    if stop.hit() {
        return Err(BackendError::Io(
            crate::builtins::task::stopped_while_opening(
                "copying the tree this VM was to be booted on",
            ),
        ));
    }
    let size = measure_copy(from, to, exclude)?;
    if size > max {
        return Err(BackendError::Io(format!(
            "refusing to copy {}: it weighs {} after excluding [{}], and the ceiling is {}. \
             A source this size is a folder of repositories or a tree with build output under \
             an unexpected name, and neither is the thing a VM is for: the copy source should be \
             the ONE repository the work is in — `Config::vm_copy_source`, where the session's own \
             `vm_source` and the repository its workspace is about are resolved — and not the \
             directory the session was started in. Raise LETIBOT_FIRECODE_COPY_MAX on purpose only \
             for a repository that genuinely weighs more than {}.",
            from.display(),
            human(size),
            exclude.join(", "),
            human(max),
            human(DEFAULT_COPY_MAX)
        )));
    }
    // The clock this copy gets: the dry run has weighed the tree, so the bound follows it rather than
    // killing a big tree and a slow disk for being what they are (see `copy_bound`).
    let bound = copy_bound(size);
    let out =
        match crate::rpc::run_command_until(rsync_cmd(from, to, exclude), bound, &|| stop.hit()) {
            crate::rpc::Ended::Answered(out) => out,
            crate::rpc::Ended::TimedOut if stop.hit() => {
                return Err(BackendError::Io(
                    crate::builtins::task::stopped_while_opening(
                        "copying the tree this VM was to be booted on",
                    ),
                ));
            }
            crate::rpc::Ended::TimedOut => {
                return Err(BackendError::Io(format!(
                    "copying {} to {} did not finish within {} s and was killed with everything it \
                 had started; nothing was placed",
                    from.display(),
                    to.display(),
                    bound.as_secs()
                )));
            }
            crate::rpc::Ended::Unstartable(why) => {
                return Err(BackendError::Io(format!(
                    "{why} (rsync is required to copy the tree a VM is booted on)"
                )));
            }
        };
    if !out.status.success() {
        return Err(BackendError::Io(format!(
            "copying {} to {}: {}",
            from.display(),
            to.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

/// Give the copy a git identity of its own before anything can run git in it.
///
/// A worktree's `.git` is a FILE naming the source repository's `worktrees/<name>` entry, so a copy
/// that keeps it is not an independent checkout: any git command in the copy reads and writes the
/// REAL worktree's index, HEAD and refs while comparing against the copy's files. The fix is a
/// bare clone that alternates on the source's objects (read-only) and keeps its own refs, moved
/// into the copy's `.git`; then HEAD is the branch the worktree was on and the index is rebuilt
/// from it, so `git status` in the copy says what the source's did and a commit made there is the
/// copy's alone.
///
/// A copy of the main checkout has a `.git` DIRECTORY and is already its own repository, so this
/// does nothing there - which is also what makes it safe to call on every copy.
fn own_git(copy: &Path, source: &Path) -> Result<(), BackendError> {
    let dot = copy.join(".git");
    if !dot.is_file() {
        return Ok(());
    }
    let linked = std::fs::read_to_string(&dot).unwrap_or_default();
    if !linked.trim_start().starts_with("gitdir:") {
        return Ok(());
    }
    let branch = git_out(
        Some(&copy.to_path_buf()),
        &["symbolic-ref", "--short", "HEAD"],
    )
    .map(|b| b.trim().to_string())
    .ok()
    .filter(|b| !b.is_empty());
    let head = git_out(Some(&copy.to_path_buf()), &["rev-parse", "HEAD"])
        .map(|h| h.trim().to_string())
        .ok()
        .filter(|h| !h.is_empty());
    let staged = copy.with_file_name(format!(
        "{}.git-own",
        copy.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "copy".into())
    ));
    let _ = std::fs::remove_dir_all(&staged);
    // `--shared` alternates on the source's object database, so this costs no bytes and the copy's
    // own commits land in its own objects directory.
    if let Err(e) = git_out(
        None,
        &[
            "clone",
            "--quiet",
            "--shared",
            "--bare",
            &source.to_string_lossy(),
            &staged.to_string_lossy(),
        ],
    ) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(BackendError::Io(format!(
            "{} is a worktree of {}, and the copy could not be given a repository of its own \
             ({e}): without one, any git command in the copy would write into the source \
             worktree's index and refs",
            copy.display(),
            source.display()
        )));
    }
    // Swap it in, keeping the old link aside until the copy is proven to have a HEAD.
    let aside = copy.with_file_name(format!(
        ".gitlink-aside-{}",
        copy.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "copy".into())
    ));
    let _ = std::fs::remove_file(&aside);
    std::fs::rename(&dot, &aside).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staged);
        BackendError::Io(format!("could not move {}: {e}", dot.display()))
    })?;
    if let Err(e) = std::fs::rename(&staged, &dot) {
        let _ = std::fs::rename(&aside, &dot);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(BackendError::Io(format!(
            "could not put a repository at {}: {e}",
            dot.display()
        )));
    }
    let done = (|| -> Result<(), String> {
        // A bare clone keeps `core.bare = true`, and a repository with a worktree in front of it
        // refuses every index command (`mixed reset is not allowed in a bare repository`). Saying
        // it is not bare is what makes the enclosing directory its worktree.
        git_out(Some(&copy.to_path_buf()), &["config", "core.bare", "false"])?;
        match &branch {
            Some(b) => {
                // SYMBOLIC, not a direct value: `update-ref HEAD refs/heads/x` writes the sha into
                // HEAD and leaves the copy detached, which is not the tree the source was on.
                git_out(
                    Some(&copy.to_path_buf()),
                    &["symbolic-ref", "HEAD", &format!("refs/heads/{b}")],
                )?;
            }
            None => {
                if let Some(h) = &head {
                    git_out(
                        Some(&copy.to_path_buf()),
                        &["update-ref", "--no-deref", "HEAD", h],
                    )?;
                }
            }
        }
        // The index the copy inherited describes the source's tree; rebuild it from this HEAD so
        // `git status` compares the copy's files against the copy's HEAD.
        git_out(Some(&copy.to_path_buf()), &["reset", "-q"])?;
        Ok(())
    })();
    match done {
        Ok(()) => {
            let _ = std::fs::remove_file(&aside);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dot);
            let _ = std::fs::rename(&aside, &dot);
            Err(BackendError::Io(format!(
                "the copy's own repository could not be given a HEAD ({e}), so it was put back \
                 as it came: a git command in it would have written into {}",
                source.display()
            )))
        }
    }
}

/// One `git` (with `-C dir` when there is one), its stdout - git's own words on failure.
fn git_out(dir: Option<&PathBuf>, args: &[&str]) -> Result<String, String> {
    let mut cmd = std::process::Command::new("git");
    if let Some(dir) = dir {
        cmd.arg("-C").arg(dir);
    }
    let out = cmd
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "git {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

/// POSIX single-quote quoting, the same policy the host backend uses.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The names a guest command cannot carry: a pair whose value a file or a command gave (a secret
/// whatever it is called), and one the call itself calls a secret. Empty is the usual case.
fn secret_names_in_a_guest(
    given: &[(String, String)],
    cmd_env: &[(String, String)],
) -> Vec<String> {
    let mut out: Vec<String> = given
        .iter()
        .map(|(k, _)| k.clone())
        .chain(
            cmd_env
                .iter()
                .filter(|(k, _)| crate::exec::boundary::is_secret_name(k))
                .map(|(k, _)| k.clone()),
        )
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The `K=V` words a guest command is spelled with: the perimeter's pairs, then the call's own,
/// which win. A command prefix rather than an `export`, because `firecode in` runs the string it
/// is given under `bash -lc` and has no env flag of its own.
fn guest_env_prefix(env: &[(String, String)], cmd_env: &[(String, String)]) -> String {
    env.iter()
        .chain(cmd_env.iter())
        .map(|(k, v)| format!("{}={} ", shell_quote(k), shell_quote(v)))
        .collect()
}

/// Delegates to the one alphabet in the tree, `letibot_transcript::media::encode_base64`, because a
/// base64 alphabet is a fact that gets spelled right in one place and subtly wrong in another. The
/// decoder below stays here: its only caller is the far side of a `firecode` read.
pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    letibot_transcript::media::encode_base64(bytes)
}

/// Shared with [`crate::remote`], whose reads and writes are the same problem over a
/// different wire: a second decoder would be the same fact written twice.
pub(crate) fn decode_base64(text: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &c in text {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            other => return Err(format!("not base64: byte {other:#x}")),
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
#[cfg(test)]
mod tests;

#[cfg(test)]
mod keep_mode_tests {
    use super::keep_mode;
    use std::os::unix::fs::PermissionsExt;

    /// The step run for real: an executable replaced through a staged file is still executable,
    /// and a new file keeps the mode it was written with.
    #[test]
    fn a_replaced_script_keeps_its_x_bit() {
        let dir = std::env::temp_dir().join(format!("keep-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("run.sh");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let staged = dir.join("run.sh.letibot-1");
        std::fs::write(&staged, "new").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o644)).unwrap();
        let script = format!(
            "{}mv -f '{}' '{}'",
            keep_mode(&staged.display().to_string(), &target.display().to_string()),
            staged.display(),
            target.display()
        );
        assert!(
            std::process::Command::new("sh")
                .arg("-c")
                .arg(&script)
                .status()
                .unwrap()
                .success()
        );
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "the script lost its mode");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");

        let fresh = dir.join("fresh.txt");
        let staged = dir.join("fresh.txt.letibot-1");
        std::fs::write(&staged, "x").unwrap();
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o644)).unwrap();
        let script = format!(
            "{}mv -f '{}' '{}'",
            keep_mode(&staged.display().to_string(), &fresh.display().to_string()),
            staged.display(),
            fresh.display()
        );
        assert!(
            std::process::Command::new("sh")
                .arg("-c")
                .arg(&script)
                .status()
                .unwrap()
                .success()
        );
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
