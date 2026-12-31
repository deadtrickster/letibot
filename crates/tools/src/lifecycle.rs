//! Owners, holdings and the read-only plan (`docs/lifecycle.md`, package G1).
//!
//! Ownership is proved by a stamp on the resource itself - a cgroup directory, a run file under
//! firecode's `runs/`, an `owner.json` in the owner root - and the store's rows are the index and
//! the journal over those stamps, never the proof. So every fact here is read from the filesystem
//! and the kernel: a discovery pass re-derives what an owner holds with no daemon, no session and
//! no `ps`. That last part is why a held resource's size and liveness come from its cgroup: a seat
//! in a sandbox cannot see host pids at all.
//!
//! Nothing here reaps. `plan` judges, and G2, G3 and G4 are the hands that act on the verdict.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use letibot_tokencore::store::{
    HoldingClass, HoldingRow, HoldingState, OwnerKind, OwnerRow, OwnerState, Result as StoreResult,
    Store,
};

use crate::exec::scope::{self, ScopeUse};

mod archive;
pub mod autoarchive;
mod config;
pub mod gate_cache;
pub mod in_use;
pub mod logs;
mod plan;
mod reap;
mod remote;
pub mod sizes;
pub mod systemd;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_autoarchive;
#[cfg(test)]
mod tests_disks;
#[cfg(test)]
mod tests_docker;
#[cfg(test)]
mod tests_item_caps;
#[cfg(test)]
mod tests_work;
pub mod units;
pub mod work;
mod worktree;
pub use archive::{Kept, fetch_bundle, keep, namespace};
pub use config::{FirecodePolicy, Settings, SharedTarget, bytes as size_bytes, config_file};
pub use plan::{
    DETACHED_JOB, HoldingView, LANDED_GRACE_MS, OwnerView, Plan, SpillHolding, Stranger,
    UNLANDED_GRACE_MS, Verdict, all_spill_holdings, bounded_holdings, judge, owner_status, plan,
    session_ages, spill_holdings, stamp_of,
};
pub use reap::{
    Act, Activity, BoxHands, COPY_OUT_DEADLINE_MS, Ended, Hands, NOTICE_LEAD_MS, Ops, Pass, busy,
    close_due, daemon_state, notice_at, pass, pass_halves,
};
pub use remote::{
    BUNDLE_RETRY_MAX_MS, BUNDLE_RETRY_MS, Bundle, Checkout, HostPass, LeaseKeeper, LeaseRenewer,
    REGENERABLE, RENEW_MS, RemoteLeases, RemoteOwner, bundle_retry_ms, collect_bundle, freed_kind,
    host_pass, is_shared, parse_sweep, regenerable, remote_holdings, remote_holdings_lines,
    renew_script, retire_bundle, shared_paths, sweep_script,
};
pub use systemd::{NoManager, Systemd, UnitManager, UnitTable};
pub use worktree::{
    Archived, OWNER_FILE, Place, Restored, STAMP_KEY, WIP_MAX_BYTES, archive_and_remove, archives,
    branch_name, drop_archive, is_package_worktree, is_worktree_path, make as make_worktree,
    make_from as make_worktree_from, package_dir, proved as worktree_proved, refs_under,
    restore as restore_worktree, restore_path, stamp as stamp_worktree, stamped_owner,
    under as worktrees_under,
};
/// The file an owner root carries: the owner id, this box, the kind and the lease. It is what a
/// reaper with no store reads, and the one thing that tells letibot's root from a directory that
/// merely sits beside it.
pub const OWNER_JSON: &str = "owner.json";

/// What an owner root holds, and the class each directory is (`docs/lifecycle.md` d.4). A directory
/// inside the root is the owner's because of where it is; the file names the owner.
pub const ROOT_DIRS: [(&str, &str, HoldingClass); 5] = [
    ("wt", "worktree", HoldingClass::Work),
    ("target", "target", HoldingClass::Cache),
    ("tmp", "tmp", HoldingClass::Cache),
    ("home", "home", HoldingClass::Cache),
    ("out", "copy-out", HoldingClass::Work),
];

/// A kind word for a holding, as the rows carry it.
pub const SCOPE: &str = "scope";
pub const VM: &str = "vm";
pub const DAEMON: &str = "daemon";
/// One owned worktree under an owner root's `wt/`, and the branch it is on (d.4, d.5).
pub const WORKTREE: &str = "worktree";
/// The refs an owner's work was kept in: `refs/letibot/archive/<owner>/…`. A record, so nothing
/// removes one on its own - `letibot gc --drop-archive` is the only door (d.8).
pub const ARCHIVE: &str = "archive";
/// The copy a VM was booted on, under letibot's firecode cache.
pub const COPY: &str = "copy";
/// A firecode state layer: the filesystem a project's guest writes, under `FIRECODE_STATE`.
pub const STATE: &str = "state";
/// What `firecode down` delivered beside it - the only copy of that work until it is fetched.
pub const COPY_OUT: &str = "copy-out";
/// A remote home or build directory, under that host's `.letibot-home`.
pub const REMOTE_HOME: &str = "home";
/// A remote jobs ledger, `<root>/.letibot-jobs/<id>`: a placement's or a fanout call's pid files.
pub const REMOTE_JOBS: &str = "jobs-ledger";
/// A fanout call's work directory on a host, `<root>/fanout-<call>`.
pub const REMOTE_FANOUT: &str = "fanout";
/// The bundle a host's own pass wrote of a stale owner's work, under `<root>/.letibot-archive/`.
/// The row is the home box's memory of it: what the file was when it was last looked at, whether
/// it came home, and - when it did not - why, and when it is worth trying again.
pub const REMOTE_BUNDLE: &str = "bundle";

/// An owner root's own record, as `owner.json` holds it. Deliberately small: a reaper that cannot
/// open the store must still be able to read an owner's id, its box and when its lease ran out.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stamp {
    pub owner: String,
    /// The home box this owner belongs to, so a root on another machine is not read as a local one.
    pub box_id: String,
    /// `session`, `package`, `subagent`, `gate`, `review`.
    pub kind: String,
    #[serde(default)]
    pub repo: Option<String>,
    pub created_ms: i64,
    /// When the owner last did anything, as this box's clock had it.
    pub lease_ms: i64,
}

impl Stamp {
    pub fn of(owner: &OwnerRow, box_id: &str) -> Stamp {
        Stamp {
            owner: owner.id.clone(),
            box_id: box_id.to_string(),
            kind: owner.kind.word().to_string(),
            repo: owner.repo.clone(),
            created_ms: owner.created_ms,
            lease_ms: owner.lease_ms,
        }
    }
}

/// Everything a discovery pass reads, so a test can point it at a fixture instead of the box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// Where owner roots live: `<gc_root>/<box>/<owner>/…`.
    pub gc_root: PathBuf,
    pub box_id: String,
    /// The `[gc]` and `[firecode]` tables this box was configured with: the shared targets, and
    /// where firecode keeps its state and its runs.
    pub settings: Settings,
    /// The directory this box's store is in - what a remote or a journal is found beside.
    pub data_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR/letibot`: a folder's daemon record is `<key>.json` in it.
    pub rundir: PathBuf,
    /// Where the launcher points daemon and room logs: `~/logs`.
    pub daemon_logs: PathBuf,
    /// firecode's `runs/`, when this box has a firecode at all.
    pub firecode_runs: Option<PathBuf>,
    /// `~/.cache/letibot/firecode`: the booted copies and the copy-outs.
    pub firecode_cache: Option<PathBuf>,
    /// `/proc`, or a fixture's.
    pub proc_root: PathBuf,
    /// `/sys/fs/cgroup`, or a fixture's.
    pub cgroup_fs: PathBuf,
    /// The docker engine this box's `[docker] engine` or `$DOCKER_HOST` names, when either does and
    /// the socket is there. `None` is a box without docker, which holds nothing of docker's.
    pub docker_engine: Option<PathBuf>,
}

impl Places {
    /// This box's own places, as every caller computes them. The owner roots are `$LETIBOT_GC_ROOT`
    /// first - a test's and a debug build's door - then `[gc] root` from the box's
    /// `leticode.toml`, then the cache directory: never the store, which a command cannot write.
    pub fn here() -> Places {
        let data_dir = data_dir();
        let settings = Settings::load_or_default();
        let gc_root = std::env::var_os("LETIBOT_GC_ROOT")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| settings.root.clone())
            .unwrap_or_else(default_gc_root);
        // `[firecode] runs` first: a box that put firecode's state on a big disk put its runs
        // there too, and asking the binary where its checkout keeps them would answer the other
        // disk.
        let runs = settings.firecode_runs.clone().or_else(|| {
            crate::firecode::firecode_available()
                .ok()
                .and_then(|bin| crate::firecode::held::runs_dir(&bin))
        });
        let cache = crate::firecode::FirecodeBackend::project_of("x")
            .parent()
            .map(Path::to_path_buf);
        Places {
            gc_root,
            box_id: box_id(),
            settings,
            data_dir,
            rundir: rundir(),
            daemon_logs: daemon_logs_dir(),
            firecode_runs: runs,
            firecode_cache: cache,
            proc_root: PathBuf::from("/proc"),
            cgroup_fs: PathBuf::from("/sys/fs/cgroup"),
            docker_engine: crate::docker::engine_socket(),
        }
    }

    /// The root of one owner's things: `<gc_root>/<box>/<owner>/`.
    pub fn owner_root(&self, owner: &str) -> PathBuf {
        self.gc_root.join(&self.box_id).join(owner)
    }

    /// The box directory every owner root sits under.
    pub fn box_dir(&self) -> PathBuf {
        self.gc_root.join(&self.box_id)
    }

    /// The two directories a build writes in, made if they are not there: this is what puts a
    /// package's cargo target and its `/tmp` inside its owner root instead of on the root disk.
    pub fn build_dirs(&self, owner: &str) -> (PathBuf, PathBuf) {
        let target = self.owner_root(owner).join("target");
        let tmp = self.owner_root(owner).join("tmp");
        let _ = std::fs::create_dir_all(&target);
        let _ = std::fs::create_dir_all(&tmp);
        (made(&target), made(&tmp))
    }

    /// Whether an owner root may be made at all. A root under a `LETIBOT_GC_ROOT` a test named is
    /// made on demand; the default one only when its parent exists, so a box that never set the
    /// key keeps its roots where the data directory already is.
    pub fn owned_root_ready(&self) -> bool {
        self.gc_root.is_dir() || std::fs::create_dir_all(&self.gc_root).is_ok()
    }

    /// The stamp on one owner root, or `None` for a directory that is not letibot's - a missing
    /// file and an unreadable one are the same answer, and both are *look, do not act*.
    pub fn stamp_at(&self, root: &Path) -> Option<Stamp> {
        let text = std::fs::read_to_string(root.join(OWNER_JSON)).ok()?;
        serde_json::from_str(&text).ok()
    }
}

/// The pairs a build inside an owner root needs, so its target and its temp files land there and
/// not on the root disk (`docs/lifecycle.md` d.4). Only when the key is set: a box that never asked
/// for a `gc.root` keeps cargo's own default, because moving a build nobody was warned about is a
/// slower surprise than the disk filling.
pub fn owner_env(places: &Places, owner: &str) -> Vec<(String, String)> {
    let Some((target, tmp)) = owner_build_dirs(places, owner) else {
        return Vec::new();
    };
    vec![
        ("CARGO_TARGET_DIR".to_string(), target.display().to_string()),
        ("TMPDIR".to_string(), tmp.display().to_string()),
        ("LETIBOT_OWNER".to_string(), owner.to_string()),
    ]
}

/// The directories [`owner_env`] points a build at, made; `None` where it sets nothing.
fn owner_build_dirs(places: &Places, owner: &str) -> Option<(PathBuf, PathBuf)> {
    if places.settings.root.is_none() && std::env::var_os("LETIBOT_GC_ROOT").is_none() {
        return None;
    }
    Some(places.build_dirs(owner))
}

/// What a session's view must hold of its own, and the env that names it: every directory it was
/// placed in or pointed at, read-write, and its children's spills read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnView {
    pub dirs: Vec<PathBuf>,
    pub children: crate::exec::confine::ChildSpills,
    pub env: Vec<(String, String)>,
}

/// [`OwnView`] for a session whose [`session_dirs`] are `spill` and `tmp`, with [`owner_env`]'s
/// directories from the same placement, so the view holds every path the env names.
pub fn own_view(places: &Places, owner: &str, spill: &Path, tmp: &Path) -> OwnView {
    let mut dirs = vec![spill.to_path_buf(), tmp.to_path_buf()];
    if let Some((target, owner_tmp)) = owner_build_dirs(places, owner) {
        dirs.extend([target, owner_tmp]);
    }
    OwnView {
        dirs,
        children: child_spills(places, owner),
        env: owner_env(places, owner),
    }
}

/// A session's two temporary directories, both under its owner root ON DISK: `spill`, where tools
/// leave artifacts too big for the transcript, and `tmp`, the `/tmp` a confined command is given.
///
/// Never the runtime directory: `$XDG_RUNTIME_DIR` is RAM, and one job's temp dirs can fill the
/// tmpfs and break every other session's gate. The runtime dir keeps sockets and records.
pub fn session_dirs(places: &Places, owner: &str) -> std::io::Result<(PathBuf, PathBuf)> {
    use std::os::unix::fs::DirBuilderExt;
    let spill = places.owner_root(owner).join(SPILL_REL);
    let session = places.owner_root(owner).join("tmp").join("session");
    for d in [&spill, &session] {
        // 0700, because what a command writes to its `/tmp` is not the next session's business.
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(d)?;
    }
    // The canonical spelling of what was just made, so the session is handed one place rather than
    // two that a reader has to resolve: see [`made`].
    Ok((made(&spill), made(&session)))
}

/// The canonical spelling of a directory that was just made.
///
/// [`box_id`] reads `/etc/hostname`, which on a renamed box may be an old name kept as a link, so
/// the scratch, the `TMPDIR` and the gate's root would be three spellings of one directory. Where
/// the link cannot be resolved the path made stands.
fn made(d: &Path) -> PathBuf {
    std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf())
}

/// Where [`session_dirs`] puts a session's spill, relative to its owner root.
pub const SPILL_REL: &str = "tmp/spill";

/// The one cache that is not rebuilt: the owner's `tmp/`, with its `tmp/spill` inside. A build
/// target is gone and `cargo` makes it again; a screenshot, a metrics file or a triage page a
/// package wrote into its scratch has no second copy. On 2026-12-30 a stop of a finished audit
/// package took 194 screenshots and its metrics with the scratch, and only what the package had
/// already published survived.
pub const SCRATCH_KIND: &str = "tmp";

/// `[gc] scratch_keep`: how long a closed owner's scratch is kept before a pass removes it.
/// Seven days is a person's working week: long enough that a finding raised on Monday still has
/// its evidence on Friday, short enough that the box's scratch stays a rounding error next to its
/// build targets (measured on lab2x1 on 2026-12-30: a week's roots hold ~100 MiB).
pub const SCRATCH_KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The scratch directory of one owner, whether or not it is on disk: `<owner root>/tmp`.
pub fn scratch_dir(places: &Places, owner: &str) -> PathBuf {
    places.owner_root(owner).join(SCRATCH_KIND)
}

/// Until when one owner's scratch is kept, in unix ms: [`SCRATCH_KEEP_MS`] (or `[gc] scratch_keep`)
/// past the moment its compute went. `None` while the owner's compute is standing: a live owner's
/// scratch is in use, not kept. An owner closed with no stamp on the close is judged from `now_ms`,
/// so a missing timestamp buys the full keep rather than spending the evidence.
pub fn scratch_kept_until(owner: &OwnerRow, keep_ms: i64, now_ms: i64) -> Option<i64> {
    if !owner.state.compute_gone() {
        return None;
    }
    Some(
        owner
            .closed_at()
            .unwrap_or(now_ms)
            .saturating_add(keep_ms.max(0)),
    )
}

/// The sentence a stop, a close and a plan give for one kept scratch: where it is, and until when.
/// Said with the path in it because the whole point is that a person can go and look.
pub fn kept_scratch_said(path: &Path, until_ms: i64, now_ms: i64) -> String {
    if now_ms >= until_ms {
        return format!(
            "{} is past its scratch keep and goes at the next pass",
            path.display()
        );
    }
    format!(
        "{} is kept until {} ({})",
        path.display(),
        stamp_of(until_ms),
        human_millis(until_ms.saturating_sub(now_ms) as u64),
    )
}

/// What a door that just closed `owner` answers about its scratch: where it is on this box, and
/// the instant a pass may remove it. The path comes first, because the whole point of the answer is
/// that a person can go and look. `None` when there is no scratch directory for that owner here —
/// a session placed on another host wrote its scratch there, and that host's sweep keeps it by the
/// same `[gc] scratch_keep`.
///
/// The close is what starts the keep. A stop answers while its own close may still be settling, so
/// a row that carries no stamp is stamped with `now_ms`: the same two facts
/// [`scratch_kept_until`] judges the plan and the pass by, not a second rule about them.
pub fn kept_scratch(
    store: &letibot_tokencore::store::Store,
    places: &Places,
    owner: &str,
    now_ms: i64,
) -> Option<(PathBuf, i64)> {
    let dir = scratch_dir(places, owner);
    if !dir.is_dir() {
        return None;
    }
    let closed = store
        .owner(owner)
        .ok()
        .flatten()
        .and_then(|row| row.closed_at())
        .unwrap_or(now_ms);
    Some((dir, closed.saturating_add(places.settings.scratch_keep())))
}

/// [`kept_scratch`] with this box's own places and owner store, for the doors that carry neither:
/// `leticode_stop`'s answer and the harness's close.
pub fn kept_scratch_here(owner: &str, now_ms: i64) -> Option<(PathBuf, i64)> {
    let places = Places::here();
    let store = letibot_tokencore::store::Store::open_reader(&crate::remote::box_store()).ok()?;
    kept_scratch(&store, &places, owner, now_ms)
}

/// What a child of `owner` is named with: a subagent of `s-1` is `s-1-sub-<n>`.
pub fn child_prefix(owner: &str) -> String {
    format!("{owner}-sub-")
}

/// The rule that puts `owner`'s children's spills in its view, read-only: the same placement as
/// [`session_dirs`], so the view cannot name a place the spills are not.
pub fn child_spills(places: &Places, owner: &str) -> crate::exec::confine::ChildSpills {
    crate::exec::confine::ChildSpills {
        owners: places.box_dir(),
        prefix: child_prefix(owner),
        rel: PathBuf::from(SPILL_REL),
    }
}

/// `$LETIBOT_DAEMON_LOGS`, else `~/logs`, where `scripts/letibot` sends each daemon's output.
pub fn daemon_logs_dir() -> PathBuf {
    std::env::var_os("LETIBOT_DAEMON_LOGS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("logs")))
        .unwrap_or_else(|| PathBuf::from("logs"))
}

/// Where each session keeps its own record streams: `<data dir>/logs/<session id>/`, the directory
/// `Config::for_the_daemon` hands the harness. `$LETIBOT_LOGS_ROOT` moves a test's, and the age rule
/// follows it so the two sides of a fixture read the same directory.
pub fn session_logs_dir(places: &Places) -> PathBuf {
    std::env::var_os("LETIBOT_LOGS_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| places.data_dir.join("logs"))
}

/// The owner roots when nothing names them: under the cache directory, never the store, which a
/// command's view hides - a session's `TMPDIR` is under them.
pub fn default_gc_root() -> PathBuf {
    cache_dir().join("gc")
}

/// `$XDG_CACHE_HOME/letibot`, else `~/.cache/letibot`: what can be rebuilt, temp files and build
/// targets among it, outside the store a command's view hides.
pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|d| d.join("letibot"))
        .unwrap_or_else(|| PathBuf::from(".letibot-cache"))
}

/// `$XDG_DATA_HOME/letibot`, else `~/.local/share/letibot`: the directory the store lives in.
/// The rule is `letibot_paths`' - the launcher, the bridge, the room and the landing root read it
/// there too, so a relative `XDG_DATA_HOME` cannot mean two directories.
pub fn data_dir() -> PathBuf {
    letibot_paths::data_dir().unwrap_or_else(|| PathBuf::from(".letibot-data"))
}

/// `$XDG_RUNTIME_DIR/letibot`, else `/run/user/<uid>/letibot`, else the temp directory - the same
/// rule the launcher and the bridge resolve, so a plan run by hand finds the daemon it is about.
///
/// Panics when a run under test would resolve the box's LIVE runtime dir:
/// [`letibot_paths::refuse_live_runtime_dir`]. A unit test of this crate asks
/// [`letibot_testenv::isolate_runtime`] first, so it states a scratch dir of its own instead.
pub fn rundir() -> PathBuf {
    #[cfg(test)]
    let xdg: Option<std::ffi::OsString> = Some(
        letibot_testenv::isolate_runtime()
            .as_os_str()
            .to_os_string(),
    );
    #[cfg(not(test))]
    let xdg: Option<std::ffi::OsString> = std::env::var_os("XDG_RUNTIME_DIR");
    rundir_given(xdg.as_deref(), letibot_paths::refuses_default_store())
}

/// [`rundir`] with both readings handed in - the runtime base and whether this process is the one
/// under test - so a test states its own directory and the unit test of the rule sets no variable.
fn rundir_given(xdg_runtime_dir: Option<&std::ffi::OsStr>, refuses_default: bool) -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let live = PathBuf::from(format!("/run/user/{uid}"));
    let base = match xdg_runtime_dir {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => {
            if live.is_dir() {
                live.clone()
            } else {
                std::env::temp_dir()
            }
        }
    };
    letibot_paths::refuse_live_runtime_dir(&base, &live, refuses_default);
    base.join("letibot")
}

/// This box's name: what a stamp says the owner belongs to, so a directory carried to another
/// machine is not read as that machine's.
pub fn box_id() -> String {
    for path in ["/proc/sys/kernel/hostname", "/etc/hostname"] {
        if let Ok(name) = std::fs::read_to_string(path) {
            let name = name.trim();
            if !name.is_empty() {
                return name.to_string();
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this-box".into())
}

/// One resource a discovery pass found on the filesystem, with the stamp that proves whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub owner: String,
    pub kind: String,
    pub host: Option<String>,
    pub handle: String,
    pub class: HoldingClass,
    pub stamp: String,
    pub bytes: Option<u64>,
    /// What the resource itself says about itself, when it says anything - a live VM's pid, a
    /// dead one's absence.
    pub why: Option<String>,
    /// The cgroup facts, when the resource is a cgroup: the answer no `ps` in another PID
    /// namespace can give.
    pub use_: Option<ScopeUse>,
    /// How old a cached size is; `None` for a measurement the plan took itself on this call.
    pub size_age_ms: Option<u64>,
    /// The size is a lower bound: the walk that measured it hit its deadline or its entry bound,
    /// so the tree is at least that big. `false` means the walk finished, or that this row carries
    /// no measurement of its own.
    pub size_partial: bool,
}

impl Found {
    pub fn row(&self, now_ms: i64) -> HoldingRow {
        HoldingRow {
            owner_id: self.owner.clone(),
            kind: self.kind.clone(),
            host: self.host.clone(),
            handle: self.handle.clone(),
            class: self.class,
            state: HoldingState::Held,
            stamp: self.stamp.clone(),
            bytes: self.bytes,
            archive: None,
            why: self.why.clone(),
            created_ms: now_ms,
            checked_ms: Some(now_ms),
            attempts: 0,
        }
    }
}

// ---------------------------------------------------------------- what an owner creates

/// How long a package or a subagent may sit with no turn, no job and no input of its own OR of a
/// session it started, before the reaper closes it (`docs/lifecycle.md` d.3): a child's work is on
/// its ancestors' lease, which `reap_pass`'s renewal is what puts there. A held session never is.
pub const PACKAGE_IDLE_TTL_MS: i64 = 30 * 60 * 1000;
/// A gate run's own: its work is done the moment its landing ends, so it is closed sooner.
pub const GATE_IDLE_TTL_MS: i64 = 10 * 60 * 1000;
/// The hard bound on a package that is not working - the backstop a missing call bound needs. It
/// fires on an owner with no turn, no job and no armed watch; one that is working is left open and
/// its starter was told an hour before the instant ([`PACKAGE_HARD_TTL_ALERT_LEAD_MS`]), and a
/// standing owner ([`OwnerRow::standing`]) is not bound by it at all.
pub const PACKAGE_HARD_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// And a gate run's.
pub const GATE_HARD_TTL_MS: i64 = 6 * 60 * 60 * 1000;
/// How far ahead of that bound the seat that started the package is told. The bound is a backstop,
/// and a backstop that fires without a word is how a standing monitor died mid-work on 2026-12-29
/// (`design/gap-followups.md`): the close was correct by the rule and useless to everyone. An hour
/// is long enough to hold the package, promote it or land it, and the seat's own sweep runs far
/// inside it.
pub const PACKAGE_HARD_TTL_ALERT_LEAD_MS: i64 = 60 * 60 * 1000;

// --------------------------------------------------------- what a package is meant to carry

/// How many work items one package carries (the operator's rule). A package that keeps taking items
/// stops being one reviewable branch and becomes a queue nobody is holding, so the cap is a door's
/// refusal and not advice: see [`item_refusal`].
pub const PACKAGE_ITEM_CAP: usize = 3;
/// How long past its FIRST item a package may still be handed one. Three items in about this much
/// time is what one package is worth; past it the next item is a package of its own.
pub const PACKAGE_ITEM_WINDOW_MS: i64 = 2 * 60 * 60 * 1000;
/// How long a package may be silent - no turn, nothing pushed - before the operator is told ONCE.
/// It is deliberately longer than [`PACKAGE_IDLE_TTL_MS`]: a package that is merely resting is
/// closed by the reaper, and only one that something is holding open reaches this.
pub const PACKAGE_SILENCE_ALERT_MS: i64 = 3 * 60 * 60 * 1000;

/// Why a package will not take another item. Two reasons because the rule has two halves: a package
/// that has carried enough, and a package whose time is up whatever it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemRefusal {
    /// It already carries `carried`, which is [`PACKAGE_ITEM_CAP`].
    Full { carried: usize },
    /// Its first item landed `since_ms` ago: past [`PACKAGE_ITEM_WINDOW_MS`].
    PastWindow { since_ms: i64 },
}

impl ItemRefusal {
    /// The words back to whoever handed the item in. It names the rule, the number, and the move
    /// that works, because a refusal with no way out turns every package into a question asked back.
    pub fn words(&self) -> String {
        match self {
            ItemRefusal::Full { carried } => format!(
                "a package carries {PACKAGE_ITEM_CAP} items and this one carries {carried}: start \
                 this as a package of its own, or land what it has first.",
            ),
            ItemRefusal::PastWindow { since_ms } => format!(
                "this package is {} past its first item and the window is {}: one package is one \
                 branch, not a running list. Land it or close it, then start the next item as a \
                 package of its own.",
                human_millis(*since_ms as u64),
                human_millis(PACKAGE_ITEM_WINDOW_MS as u64),
            ),
        }
    }
}

/// Whether this package may take one more item right now. `carried` is what it already holds - the
/// brief that opened it is item one - and `first_item_ms` is when that first item landed.
/// A package with no recorded first item takes the item and starts its clock: this door has simply
/// not seen one yet, which is not a reason to refuse.
pub fn item_refusal(
    carried: usize,
    first_item_ms: Option<i64>,
    now_ms: i64,
) -> Option<ItemRefusal> {
    if carried >= PACKAGE_ITEM_CAP {
        return Some(ItemRefusal::Full { carried });
    }
    let first = first_item_ms?;
    let since = now_ms.saturating_sub(first);
    (since >= PACKAGE_ITEM_WINDOW_MS).then_some(ItemRefusal::PastWindow { since_ms: since })
}

/// A package that has neither turned nor pushed for [`PACKAGE_SILENCE_ALERT_MS`]: the fact behind
/// one operator-visible alert. Read it from the records the door already has; nothing here runs a
/// command or asks a daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stall {
    /// The last turn it took, as this box's clock had it. `None` = none this record has.
    pub last_turn_ms: Option<i64>,
    /// The last push its work made. `None` means NO RECORD of one, which is not the same fact as
    /// *nothing was pushed*: a door that cannot read the branch's ref says it cannot tell.
    pub last_push_ms: Option<i64>,
    /// The reading's own instant, so the words and the numbers come from one moment.
    pub now_ms: i64,
    /// When this became true: the later of the two stamps plus [`PACKAGE_SILENCE_ALERT_MS`]. A
    /// sender keys its one notice on it - the same instant is the same alert, so a pass that runs
    /// again in a minute says nothing - and a turn or a push moves it, arming the next episode.
    pub due_ms: i64,
}

impl Stall {
    /// How long it has been silent: since the later of its turn and its push.
    pub fn silent_ms(&self) -> i64 {
        let last = [self.last_turn_ms, self.last_push_ms]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or(self.now_ms);
        self.now_ms.saturating_sub(last)
    }

    /// The alert's one line. It says WHICH of the two has not happened, for as long as each has
    /// gone without, because "silent" alone cannot tell a stalled package from a finished one. A
    /// stamp that is absent is said as *no record of it*, never as *it did not happen*.
    pub fn words(&self) -> String {
        let gone = |ms: Option<i64>, said: &str, unrecorded: &str| match ms {
            Some(at) => format!(
                "{said} for {}",
                human_millis(self.now_ms.saturating_sub(at) as u64)
            ),
            None => unrecorded.to_string(),
        };
        format!(
            "silent for {}: {}, {}",
            human_millis(self.silent_ms() as u64),
            gone(self.last_turn_ms, "no turn", "no turn in its record"),
            gone(
                self.last_push_ms,
                "nothing pushed",
                "no push this side can read"
            ),
        )
    }
}

/// Is this package stalled, on the two stamps a door can read? A push resets the clock, because a
/// push is the work arriving. A package with neither stamp has no clock to run and answers `None`:
/// nothing is known about it, and "nothing is known" is not an alert to raise.
pub fn stall_of(
    last_turn_ms: Option<i64>,
    last_push_ms: Option<i64>,
    now_ms: i64,
) -> Option<Stall> {
    let last = match (last_turn_ms, last_push_ms) {
        (Some(turn), Some(push)) => turn.max(push),
        (Some(turn), None) => turn,
        (None, Some(push)) => push,
        (None, None) => return None,
    };
    if now_ms.saturating_sub(last) < PACKAGE_SILENCE_ALERT_MS {
        return None;
    }
    Some(Stall {
        last_turn_ms,
        last_push_ms,
        now_ms,
        due_ms: last + PACKAGE_SILENCE_ALERT_MS,
    })
}

/// A package whose hard bound is inside [`PACKAGE_HARD_TTL_ALERT_LEAD_MS`]: the instant the reaper
/// would close it, and how far off that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClosingSoon {
    /// `live_since + hard_ttl`, on the owner row's own clock. A sender keys its one notice on this:
    /// the same instant is the same alert, and a reopen re-stamps `live_since` into a new one.
    pub closes_at: i64,
    /// How long from the reading's instant the reaper would close it. Negative means the instant has
    /// passed and the owner is still open, which is only true while something is running.
    pub in_ms: i64,
    /// The bound itself, for the words.
    pub ttl_ms: i64,
}

/// Is this owner's hard bound inside the alert's lead? `None` for a standing owner, the one the
/// bound does not apply to, and for an owner with no hard TTL (a session). An owner whose instant
/// has already gone by is still answered: the reaper left it open because a turn, a job or a watch
/// was running, and the starter is owed to know the bound is spent rather than learn it at the next
/// close that does come.
pub fn closing_soon(
    live_since_ms: i64,
    hard_ttl_ms: Option<i64>,
    standing: bool,
    now_ms: i64,
) -> Option<ClosingSoon> {
    if standing {
        return None;
    }
    let ttl_ms = hard_ttl_ms?;
    let closes_at = live_since_ms + ttl_ms;
    Some(ClosingSoon {
        closes_at,
        in_ms: closes_at.saturating_sub(now_ms),
        ttl_ms,
    })
    .filter(|c| c.in_ms <= PACKAGE_HARD_TTL_ALERT_LEAD_MS)
}

/// The owner row an open writes: a new one, or the row this id already has with the operator's
/// hold, the landing and the creation kept and its state `live` again - which is what a resume of
/// a closed owner is (`docs/lifecycle.md` d.3). The TTLs come from the kind, so a session that
/// becomes a package cannot keep a session's never.
pub fn owner_for_open(
    store: &Store,
    id: &str,
    kind: OwnerKind,
    repo: Option<String>,
    now_ms: i64,
) -> StoreResult<OwnerRow> {
    let existing = store.owner(id)?;
    let (idle_ttl_ms, hard_ttl_ms) = match kind {
        OwnerKind::Package | OwnerKind::Subagent | OwnerKind::Review => {
            (Some(PACKAGE_IDLE_TTL_MS), Some(PACKAGE_HARD_TTL_MS))
        }
        OwnerKind::Gate => (Some(GATE_IDLE_TTL_MS), Some(GATE_HARD_TTL_MS)),
        OwnerKind::Session => (None, None),
    };
    let mut row = OwnerRow::live(id, kind, repo, now_ms);
    row.idle_ttl_ms = idle_ttl_ms;
    row.hard_ttl_ms = hard_ttl_ms;
    if let Some(was) = existing {
        row.created_ms = was.created_ms;
        // A restart of a live owner keeps its clock; only a return from a close restarts it.
        if was.state == OwnerState::Live {
            row.live_since_ms = was.live_since_ms;
        }
        row.held_until_ms = was.held_until_ms;
        row.landed_sha = was.landed_sha;
        row.parent_id = was.parent_id;
        // Standing is the owner's own kind of life and no open takes it away: the daemon that
        // reopens a monitor package writes its row from scratch, and dropping this would put it
        // back under the bound that killed it.
        row.standing = was.standing;
        // The close is a fact, and a resume does not rewrite it: a row that lost `closed_ms` on
        // its way back to `live` would make `letibot gc --log` answer nothing about why it was
        // shut, and the plan would count a first close that never happened. The latest close
        // stays too: the next close re-stamps it, and the grace runs from that one.
        row.closed_ms = was.closed_ms;
        row.closed_why = was.closed_why;
        row.last_closed_ms = was.last_closed_ms;
    }
    Ok(row)
}

/// The queue proved an owner's work is on its target: write the landing down, so the plan's landed
/// grace (1h) applies instead of the unlanded one (24h). Only a row that already exists is touched -
/// a queue entry's owner is a session id, and a landing must never invent an owner for it.
pub fn set_landed(store: &Store, owner: &str, sha: &str) -> StoreResult<bool> {
    let Some(mut row) = store.owner(owner)? else {
        return Ok(false);
    };
    row.landed_sha = Some(sha.to_string());
    store.put_owner(&row)?;
    Ok(true)
}

/// Write an owner's row and its root, then the holdings the filesystem already proves. The row
/// goes first and the root second: a row with no resource is harmless, a resource with no row is
/// the leak this whole package exists to stop.
pub fn register(store: &Store, places: &Places, owner: &OwnerRow) -> StoreResult<()> {
    store.put_owner(owner)?;
    let root = places.owner_root(&owner.id);
    std::fs::create_dir_all(&root).map_err(|e| {
        letibot_tokencore::store::StoreError::Refused(format!(
            "could not make the owner root {} ({e}): its directories are the stamp every pass \
             reads",
            root.display()
        ))
    })?;
    let stamp = Stamp::of(owner, &places.box_id);
    let text = serde_json::to_string_pretty(&stamp)?;
    std::fs::write(root.join(OWNER_JSON), text).map_err(|e| {
        letibot_tokencore::store::StoreError::Refused(format!(
            "could not write {}: {e}",
            root.join(OWNER_JSON).display()
        ))
    })?;
    // And what the filesystem already proves, written down beside it: `refresh` is the same walk a
    // plan does, so the index starts out true instead of empty.
    refresh(store, owner, places)?;
    Ok(())
}

/// One discovery pass for one owner, written down: every holding the filesystem proves is upserted
/// (so a row deleted by hand comes back), and every row the walk no longer finds is `gone`. This is
/// the pass a daemon runs; `letibot gc` runs [`discover`] and writes nothing.
pub fn refresh(store: &Store, owner: &OwnerRow, places: &Places) -> StoreResult<Vec<HoldingRow>> {
    let now = now_ms();
    let found = discover_all(store, owner, places);
    let mut written = Vec::with_capacity(found.len());
    for f in &found {
        let row = f.row(now);
        store.put_holding(&row)?;
        written.push(row);
    }
    for row in store.holdings_of(&owner.id)? {
        let still = found
            .iter()
            .any(|f| f.kind == row.kind && f.handle == row.handle && f.host == row.host);
        if !still && row.state.present() {
            store.put_holding(&HoldingRow {
                state: HoldingState::Gone,
                why: Some("the pass found no such resource on this box".into()),
                checked_ms: Some(now),
                ..row
            })?;
        }
    }
    Ok(written)
}

// ---------------------------------------------------------------- the discovery walk

/// Whether a discovery pass measures a tree now or reads the background size cache. The request
/// path uses [`SizeMode::Cached`] so no MCP call walks an owner's build tree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SizeMode {
    Live,
    Cached,
}

fn measure(path: &Path, mode: SizeMode) -> (Option<u64>, bool, Option<u64>) {
    match mode {
        SizeMode::Live => {
            let (bytes, complete) = size_of(path);
            (bytes, complete, None)
        }
        SizeMode::Cached => {
            let reading = sizes::cached(path);
            (reading.bytes, reading.complete, reading.age_ms)
        }
    }
}

/// Every resource this box can still prove is this owner's, re-derived from the filesystem and the
/// kernel alone - the owner row says what to look for, never which holdings exist.
pub fn discover(owner: &OwnerRow, places: &Places) -> Vec<Found> {
    discover_with(owner, places, SizeMode::Live)
}

fn discover_with(owner: &OwnerRow, places: &Places, mode: SizeMode) -> Vec<Found> {
    let mut out = Vec::new();
    out.extend(from_root(owner, places, mode));
    out.extend(from_daemon(owner, places));
    out.extend(scopes_of(owner, places));
    out.extend(from_firecode(owner, places, mode));
    out.extend(from_docker(owner, places));
    out
}

/// The engine's own answer, through the label the proxy put on: `docs/lifecycle.md` d.4's docker
/// stamp. A container or a network is `compute` and goes at close; a volume is `work` and waits for
/// the work grace. An engine that did not answer contributes nothing - not being able to tell is a
/// reason to keep, never to reap (d.4 rule 8).
fn from_docker(owner: &OwnerRow, places: &Places) -> Vec<Found> {
    let Some(engine) = &places.docker_engine else {
        return Vec::new();
    };
    let engine = crate::docker::Socket::at(engine);
    match crate::docker::discovered(&engine, &owner.id) {
        Ok(found) => found
            .into_iter()
            .map(|d| Found {
                owner: owner.id.clone(),
                kind: d.kind.to_string(),
                host: None,
                handle: d.handle,
                class: d.class,
                stamp: format!("the label `{}={}`", crate::docker::LABEL_OWNER, owner.id),
                bytes: d.bytes,
                why: Some(d.why),
                use_: None,
                size_age_ms: None,
                size_partial: false,
            })
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// [`discover`] over the background size cache: the request path's half of a plan. No tree is
/// walked on this thread; a missing size is queued for the worker and appears on a later call.
pub(crate) fn discover_all_cached(store: &Store, owner: &OwnerRow, places: &Places) -> Vec<Found> {
    discover_all_with(store, owner, places, SizeMode::Cached)
}

/// [`discover`], plus what a row already in the store still names.
///
/// The scope walk starts from the DAEMON's `/proc` entry, so a dead daemon takes the evidence
/// with it while its delegated cgroup may still hold the owner's processes; the row still names
/// them. A WORK holding may sit outside the owner root (an adopted worktree), found by its row and
/// checked against the disk and the repository before it is believed.
///
/// A `stuck` holding is carried, so the plan keeps saying it and nothing re-tries it in the dark.
pub fn discover_all(store: &Store, owner: &OwnerRow, places: &Places) -> Vec<Found> {
    discover_all_with(store, owner, places, SizeMode::Live)
}

fn discover_all_with(
    store: &Store,
    owner: &OwnerRow,
    places: &Places,
    mode: SizeMode,
) -> Vec<Found> {
    let mut out = discover_with(owner, places, mode);
    for row in store.holdings_of(&owner.id).unwrap_or_default() {
        if row.state == HoldingState::Gone {
            continue;
        }
        if out
            .iter()
            .any(|f| f.kind == row.kind && f.handle == row.handle)
        {
            continue;
        }
        if row.kind == WORKTREE || row.kind == work::BRANCH {
            // Only while the thing is still there: a row whose tree or branch is gone is the
            // refresh walk's `gone`, not a resource a second step could act on.
            let there = if row.kind == WORKTREE {
                Path::new(&row.handle).exists()
            } else {
                owner
                    .repo
                    .as_deref()
                    .is_some_and(|r| crate::git::branch_head(Path::new(r), &row.handle).is_some())
            };
            if there {
                out.push(Found {
                    owner: owner.id.clone(),
                    kind: row.kind.clone(),
                    host: row.host.clone(),
                    handle: row.handle.clone(),
                    class: HoldingClass::Work,
                    stamp: row.stamp.clone(),
                    bytes: row.bytes,
                    why: row.why.clone(),
                    use_: None,
                    size_age_ms: None,
                    size_partial: false,
                });
            }
            continue;
        }
        if row.kind != SCOPE {
            continue;
        }
        let path = PathBuf::from(&row.handle);
        let Some(use_) = scope::use_at(&path) else {
            continue;
        };
        out.push(Found {
            owner: owner.id.clone(),
            kind: SCOPE.to_string(),
            host: row.host.clone(),
            handle: row.handle.clone(),
            class: HoldingClass::Compute,
            stamp: format!("the kernel's own directory, {}", path.display()),
            bytes: use_.memory_current,
            why: Some(scope_clause(&use_)),
            use_: Some(use_),
            size_age_ms: None,
            size_partial: false,
        });
    }
    out
}

/// One line saying what a cgroup's facts are, for a row's `why` or a listing.
pub fn scope_clause(u: &ScopeUse) -> String {
    u.clause()
}

/// `6.1 GiB`, `38.0 GiB`, `512 KiB`: the one spelling every plan line uses.
pub fn human_bytes(n: u64) -> String {
    scope::human_bytes(n)
}

/// `12m`, `1h02m`: a span as a person reads it.
pub fn human_millis(ms: u64) -> String {
    scope::human_millis(ms)
}

/// The owner root's own directories: each one a holding because of where it is, and the file beside
/// them naming whose it is.
fn from_root(owner: &OwnerRow, places: &Places, mode: SizeMode) -> Vec<Found> {
    let root = places.owner_root(&owner.id);
    let Some(stamp) = places.stamp_at(&root) else {
        return Vec::new();
    };
    if stamp.owner != owner.id || stamp.box_id != places.box_id {
        // A root that names another owner or another box is not this owner's, whatever its path
        // says: the file disagrees with the directory, and the file is the proof.
        return Vec::new();
    }
    let mut out = Vec::new();
    for (dir, kind, class) in ROOT_DIRS {
        let path = root.join(dir);
        if !path.is_dir() {
            continue;
        }
        // `wt/` is one holding per worktree, not one for the directory: a worktree is archived and
        // removed on its own, and a directory's size is not a thing a settle step can act on.
        if dir == "wt" {
            let paths = worktree::under(&root);
            if paths.is_empty() {
                let (bytes, complete, size_age_ms) = measure(&path, mode);
                out.push(Found {
                    owner: owner.id.clone(),
                    kind: kind.to_string(),
                    host: None,
                    handle: path.display().to_string(),
                    class,
                    stamp: format!("{} names this owner", root.join(OWNER_JSON).display()),
                    bytes,
                    why: (!complete)
                        .then(|| "its size was not measured whole (too big to walk)".into()),
                    use_: None,
                    size_age_ms,
                    size_partial: !complete,
                });
                continue;
            }
            for wt in paths {
                out.extend(worktree_found(owner, &root, &wt, mode));
            }
            continue;
        }
        let (bytes, complete, size_age_ms) = measure(&path, mode);
        out.push(Found {
            owner: owner.id.clone(),
            kind: kind.to_string(),
            host: None,
            handle: path.display().to_string(),
            class,
            stamp: format!("{} names this owner", root.join(OWNER_JSON).display()),
            bytes,
            why: (!complete).then(|| "its size was not measured whole (too big to walk)".into()),
            use_: None,
            size_age_ms,
            size_partial: !complete,
        });
    }
    if let Some(repo) = owner.repo.as_deref()
        && let Ok(refs) =
            worktree::refs_under(std::path::Path::new(repo), &namespace(&owner.id, "wt"))
        && !refs.is_empty()
    {
        out.push(Found {
            owner: owner.id.clone(),
            kind: ARCHIVE.to_string(),
            host: None,
            handle: namespace(&owner.id, "wt"),
            class: HoldingClass::Record,
            stamp: format!("{} ref(s) under refs/letibot/archive", refs.len()),
            bytes: None,
            why: Some(format!(
                "{} ref(s); `letibot gc --restore {}` puts the work back",
                refs.len(),
                owner.id
            )),
            use_: None,
            size_age_ms: None,
            size_partial: false,
        });
    }
    out
}

/// One worktree of an owner root, and the branch it is on, each as its own holding: the worktree is
/// the tree, the branch is the ref, and a settle step ends both.
fn worktree_found(
    owner: &OwnerRow,
    root: &std::path::Path,
    wt: &std::path::Path,
    mode: SizeMode,
) -> Vec<Found> {
    let mut out = Vec::new();
    let repo = owner.repo.as_deref().map(std::path::PathBuf::from);
    let branch = worktree::branch_of(wt);
    let proved = repo
        .as_deref()
        .and_then(|r| worktree::proved(r, wt, branch.as_deref(), &owner.id));
    let stamp = match (&proved, &repo) {
        (Some(why), _) => why.clone(),
        (None, Some(repo)) if worktree::stamped_owner(wt).is_some() => format!(
            "{} names an owner that is not this one, and branch.{} names nobody",
            wt.display(),
            branch.clone().unwrap_or_default()
        ),
        (None, _) => format!(
            "no stamp file in its git directory and no owner key in {}",
            repo.as_deref()
                .map(|r| r.display().to_string())
                .unwrap_or_default()
        ),
    };
    let (bytes, complete, size_age_ms) = measure(wt, mode);
    out.push(Found {
        owner: owner.id.clone(),
        kind: WORKTREE.to_string(),
        host: None,
        handle: wt.display().to_string(),
        class: HoldingClass::Work,
        stamp: stamp.clone(),
        bytes,
        why: (!complete).then(|| "its size was not measured whole (too big to walk)".into()),
        use_: None,
        size_age_ms,
        size_partial: !complete,
    });
    if let Some(branch) = branch {
        out.push(Found {
            owner: owner.id.clone(),
            kind: work::BRANCH.to_string(),
            host: None,
            handle: branch,
            class: HoldingClass::Work,
            stamp,
            bytes: None,
            why: Some(format!(
                "the branch this worktree is on, under {}",
                root.display()
            )),
            use_: None,
            size_age_ms: None,
            size_partial: false,
        });
    }
    out
}

/// One daemon's runtime record: what the launcher wrote under `$RUNDIR` when it started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonRec {
    pub path: PathBuf,
    /// The pid the launcher started. Not trusted alone (d.4): the record is the proof of whose it
    /// is, and the pid read now with its start time is the identity a signal is sent to.
    pub pid: Option<u32>,
    pub socket: String,
}

/// The file beside a daemon's socket that makes its next stop keep the host jobs for the next
/// daemon (`docs/lifecycle.md`, "Jobs across a restart"). The launcher's `--restart` and the
/// reaper both leave it; the daemon removes it when it takes it.
pub fn restart_marker(socket: &Path) -> PathBuf {
    let mut name = socket.as_os_str().to_os_string();
    name.push(".restart");
    PathBuf::from(name)
}

/// One runtime record as its three readers want the same facts: the daemon's workspace, its pid
/// when the record says one, and its socket. `None` for a room's or a forward's record, which name a
/// directory nobody works in, for one naming no workspace, and for text that is not a record.
pub fn daemon_record(text: &str) -> Option<(String, Option<u32>, String)> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if v.get("room").is_some() || v.get("forward").is_some() {
        return None;
    }
    let workspace = v.get("workspace").and_then(|w| w.as_str())?.to_string();
    let pid = v
        .get("pid")
        .and_then(|p| p.as_u64())
        .and_then(|p| u32::try_from(p).ok())
        .filter(|p| *p > 0);
    let socket = v
        .get("socket")
        .and_then(|s| s.as_str())
        .unwrap_or_default()
        .to_string();
    Some((workspace, pid, socket))
}

/// Every runtime record that names a workspace, in the runtime directory. A room or a forward is
/// a record of its own kind and names a directory nobody works in, so it is not here.
pub fn daemon_records(places: &Places) -> Vec<(PathBuf, String, Option<u32>, String)> {
    daemon_records_in(&places.rundir)
}

/// [`daemon_records`] for a runtime directory named directly, which is what the archive rule's
/// `Here` carries so a test can point it at a fixture.
pub fn daemon_records_in(rundir: &Path) -> Vec<(PathBuf, String, Option<u32>, String)> {
    let Ok(entries) = std::fs::read_dir(rundir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Some((workspace, pid, socket)) = daemon_record(&text) else {
            continue;
        };
        out.push((path, workspace, pid, socket));
    }
    out
}

/// The records of the daemons serving this owner's repository.
pub fn daemons_of(owner: &OwnerRow, places: &Places) -> Vec<DaemonRec> {
    let Some(repo) = owner.repo.as_deref() else {
        return Vec::new();
    };
    let wanted = std::fs::canonicalize(repo).unwrap_or_else(|_| PathBuf::from(repo));
    daemon_records(places)
        .into_iter()
        .filter(|(_, workspace, _, _)| {
            std::fs::canonicalize(workspace).unwrap_or_else(|_| PathBuf::from(workspace)) == wanted
        })
        .map(|(path, _, pid, socket)| DaemonRec { path, pid, socket })
        .collect()
}

/// The daemon that serves this owner: its record under the rundir, and the process the record
/// names. A record whose workspace is not this owner's is another folder's daemon.
fn from_daemon(owner: &OwnerRow, places: &Places) -> Vec<Found> {
    let Some(repo) = owner.repo.as_deref() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rec in daemons_of(owner, places) {
        let alive = rec
            .pid
            .is_some_and(|p| crate::firecode::held::alive(&places.proc_root, p));
        let handle = match rec.pid {
            Some(p) => format!("pid:{p}"),
            None => rec.path.display().to_string(),
        };
        out.push(Found {
            owner: owner.id.clone(),
            kind: DAEMON.to_string(),
            host: None,
            handle,
            class: HoldingClass::Compute,
            stamp: format!(
                "{} and {}",
                rec.path.display(),
                places.proc_root.join("pid").display()
            ),
            bytes: None,
            why: Some(if alive {
                format!("serving {} on {}", repo, rec.socket)
            } else {
                format!(
                    "the record is here and no process is at {}: its daemon is gone",
                    rec.pid.map(|p| p.to_string()).unwrap_or_default()
                )
            }),
            use_: None,
            size_age_ms: None,
            size_partial: false,
        });
    }
    out
}

/// The cgroup subtrees of this owner's daemon: `session.<id>` under a `letibot.<pid>.<n>` root,
/// found from the daemon's own `/proc/<pid>/cgroup`. A scope is the only place a process's
/// lifetime and its memory can be read without a pid list, which is the whole reason a plan uses it.
fn scopes_of(owner: &OwnerRow, places: &Places) -> Vec<Found> {
    let mut out = Vec::new();
    for base in cgroup_bases(owner, places) {
        let Ok(entries) = std::fs::read_dir(&base) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("letibot.") {
                continue;
            }
            let scope = entry.path().join(format!("session.{}", owner.id));
            let Some(use_) = scope::use_at(&scope) else {
                continue;
            };
            out.push(Found {
                owner: owner.id.clone(),
                kind: SCOPE.to_string(),
                host: None,
                handle: scope.display().to_string(),
                class: HoldingClass::Compute,
                stamp: format!("the kernel's own directory, {}", scope.display()),
                bytes: use_.memory_current,
                why: Some(scope_clause(&use_)),
                use_: Some(use_),
                size_age_ms: None,
                size_partial: false,
            });
        }
    }
    out
}

/// Where this owner's daemon may have put its cgroup trees: the daemon's own cgroup, and the leaf
/// it steps into to get a memory delegation (`exec::scope::Cgroup2::probe`).
fn cgroup_bases(owner: &OwnerRow, places: &Places) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for pid in daemon_pids(owner, places) {
        let Ok(text) =
            std::fs::read_to_string(places.proc_root.join(pid.to_string()).join("cgroup"))
        else {
            continue;
        };
        let Some(rel) = text.lines().find_map(|l| l.strip_prefix("0::")) else {
            continue;
        };
        let base = places.cgroup_fs.join(rel.trim().trim_start_matches('/'));
        out.push(base.clone());
        out.push(base.join(crate::exec::scope::DAEMON_LEAF));
    }
    out.sort();
    out.dedup();
    out
}

/// The pids this owner's daemon is at: the pid its own row records, because a repo's records name
/// every daemon of that repo and two owners of one repo are not one daemon. A row from before that
/// pair existed falls back to the records, which is all it has.
fn daemon_pids(owner: &OwnerRow, places: &Places) -> Vec<u32> {
    if let Some(pid) = owner.daemon_pid {
        return vec![pid];
    }
    daemons_of(owner, places)
        .into_iter()
        .filter_map(|r| r.pid)
        .collect()
}

/// firecode's own records: the live run (its `owner` file, written at `up`), the copy it was booted
/// on, and the copy-out beside it - the last being the only copy of that work until it is fetched.
fn from_firecode(owner: &OwnerRow, places: &Places, mode: SizeMode) -> Vec<Found> {
    let mut out = Vec::new();
    let live = places
        .firecode_runs
        .as_deref()
        .map(|runs| crate::firecode::held::live_vms(runs, &places.proc_root))
        .unwrap_or_default();
    if let Some(runs) = &places.firecode_runs {
        let owned = |run: &str| -> Option<String> {
            std::fs::read_to_string(runs.join(run).join("owner"))
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        // The live VMs first: their fires are the ones the plan reports a pid for.
        for vm in &live {
            if owned(&vm.run).as_deref() != Some(owner.id.as_str()) {
                continue;
            }
            out.push(Found {
                owner: owner.id.clone(),
                kind: VM.to_string(),
                host: None,
                handle: vm.run.clone(),
                class: HoldingClass::Compute,
                stamp: format!(
                    "{} names its owner",
                    runs.join(&vm.run).join("owner").display()
                ),
                // The VM's memory is the firecracker process's, in the run's own cgroup: the same
                // two numbers a session's cgroup gives, so `holds --top` can add them to the owner
                // that boots it (G5, d.7).
                bytes: vm.cgroup.as_deref().and_then(|c| {
                    std::fs::read_to_string(c.join("memory.current"))
                        .ok()
                        .and_then(|v| v.trim().parse().ok())
                }),
                why: Some(vm.line()),
                use_: vm.cgroup.as_deref().and_then(scope::use_at),
                size_age_ms: None,
                size_partial: false,
            });
        }
        // And a run whose owner file names it but whose firecracker is gone: a record, not a VM.
        if let Ok(entries) = std::fs::read_dir(runs) {
            for entry in entries.flatten() {
                let run = entry.file_name().to_string_lossy().into_owned();
                if owned(&run).as_deref() != Some(owner.id.as_str())
                    || live.iter().any(|v| v.run == run)
                {
                    continue;
                }
                let (bytes, complete, size_age_ms) = measure(&entry.path(), mode);
                out.push(Found {
                    owner: owner.id.clone(),
                    kind: VM.to_string(),
                    host: None,
                    handle: run.clone(),
                    class: HoldingClass::Record,
                    stamp: format!("{} names its owner", runs.join(&run).join("owner").display()),
                    bytes,
                    why: Some(
                        "its owner file is here and no firecracker carries its id: the run is over, \
                         its directory is a record"
                            .into(),
                    ),
                    use_: None,
                    size_age_ms,
                    size_partial: !complete,
                });
            }
        }
    }
    // A firecode state layer: the guest's own filesystem for this owner's project. It is a cache
    // (the tree it holds is rebuilt from the source), and firecode's own `gc --state` is what
    // removes one: a `rm -rf` under firecode's state root is the reap-by-pattern this design
    // refuses. Only a layer named for the owner is claimed - the project a VM is booted on is
    // named by the session id, so that is the layer this owner provably has.
    if let Some(state) = &places.settings.firecode_state {
        let layer = state.join(&owner.id);
        if layer.is_dir() {
            let (bytes, complete, size_age_ms) = measure(&layer, mode);
            out.push(Found {
                owner: owner.id.clone(),
                kind: STATE.to_string(),
                host: None,
                handle: layer.display().to_string(),
                class: HoldingClass::Cache,
                stamp: format!(
                    "a state layer named for its owner under {}",
                    state.display()
                ),
                bytes,
                why: (!complete).then(|| "its size was not measured whole".into()),
                use_: None,
                size_age_ms,
                size_partial: !complete,
            });
        }
    }
    // The booted copy (a cache) and the copy-out beside it (work).
    if let Some(cache) = &places.firecode_cache {
        let copy = cache.join(&owner.id);
        if copy.is_dir() {
            let (bytes, complete, size_age_ms) = measure(&copy, mode);
            out.push(Found {
                owner: owner.id.clone(),
                kind: COPY.to_string(),
                host: None,
                handle: copy.display().to_string(),
                class: HoldingClass::Cache,
                stamp: format!("a copy named for its owner under {}", cache.display()),
                bytes,
                why: (!complete).then(|| "its size was not measured whole".into()),
                use_: None,
                size_age_ms,
                size_partial: !complete,
            });
        }
        let prefix = format!("{}-", owner.id);
        if let Ok(entries) = std::fs::read_dir(cache) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with(&prefix) || !entry.path().is_dir() {
                    continue;
                }
                let (bytes, complete, size_age_ms) = measure(&entry.path(), mode);
                out.push(Found {
                    owner: owner.id.clone(),
                    kind: COPY_OUT.to_string(),
                    host: None,
                    handle: entry.path().display().to_string(),
                    class: HoldingClass::Work,
                    stamp: format!("a copy-out named for its owner under {}", cache.display()),
                    bytes,
                    why: (!complete).then(|| "its size was not measured whole".into()),
                    use_: None,
                    size_age_ms,
                    size_partial: !complete,
                });
            }
        }
    }
    out
}

/// What sits in the places letibot writes and names no owner it knows: the "looks like ours" list.
/// A pattern only ever produces a row here, never a reap (`docs/lifecycle.md` c.4).
pub fn unowned(places: &Places, known: &BTreeSet<String>) -> Vec<Found> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(places.box_dir()) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if known.contains(&name) {
                continue;
            }
            let stamp = places.stamp_at(&entry.path());
            let (bytes, complete) = size_of(&entry.path());
            out.push(Found {
                owner: stamp
                    .as_ref()
                    .map(|s| s.owner.clone())
                    .unwrap_or_else(|| format!("unrecorded:{name}")),
                kind: "root".to_string(),
                host: None,
                handle: entry.path().display().to_string(),
                class: HoldingClass::Work,
                stamp: match &stamp {
                    Some(s) => format!(
                        "{} names `{}`",
                        entry.path().join(OWNER_JSON).display(),
                        s.owner
                    ),
                    None => format!("no {} in it", OWNER_JSON),
                },
                bytes,
                why: Some(match &stamp {
                    Some(s) => format!(
                        "it carries a stamp for `{}`, which this store does not know",
                        s.owner
                    ),
                    None => "it looks like an owner root and nothing in it says whose".into(),
                }),
                use_: None,
                size_age_ms: None,
                size_partial: !complete,
            });
        }
    }
    if let Some(cache) = &places.firecode_cache
        && let Ok(entries) = std::fs::read_dir(cache)
    {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if owner_of_cache_name(&name).is_some_and(|o| known.contains(&o)) {
                continue;
            }
            // Only the two shapes letibot writes: `<owner>` and `<owner>-<stamp>`.
            if owner_of_cache_name(&name).is_none() {
                continue;
            }
            let (bytes, complete) = size_of(&entry.path());
            out.push(Found {
                owner: format!("unrecorded:{name}"),
                kind: COPY.to_string(),
                host: None,
                handle: entry.path().display().to_string(),
                class: HoldingClass::Cache,
                stamp: format!("named for an owner under {}", cache.display()),
                bytes,
                why: Some("its name says whose it is and this store has no such owner".into()),
                use_: None,
                size_age_ms: None,
                size_partial: !complete,
            });
        }
    }
    out
}

/// The owner a firecode cache directory is named for: `<owner>` or `<owner>-<stamp>`. `None` for a
/// name in neither shape, which is somebody else's directory and not a candidate at all.
fn owner_of_cache_name(name: &str) -> Option<String> {
    if name.starts_with("s-") {
        // `s-<digits>` is an owner; `s-<digits>-<stamp>` is a copy-out for it.
        let mut parts = name.split('-');
        parts.next();
        let digits = parts.next()?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return Some(format!("s-{digits}"));
    }
    None
}

/// How big a path is, and whether the walk finished. A directory too big to walk inside the budget
/// answers the size it reached and `false`, which every caller says rather than passing off as a
/// measurement - on a box with two 38G targets, an honest partial number beats a hung plan.
pub fn size_of(path: &Path) -> (Option<u64>, bool) {
    sizes::walk_bounded(path, std::time::Duration::from_millis(250), 200_000)
}

/// How many bounded size walks this process has started: the status path's test reads the delta
/// around one call to prove it read the cache and walked nothing.
pub fn size_walks() -> u64 {
    sizes::walks()
}

/// This box's clock, as the store's rows are stamped.
pub fn now_ms() -> i64 {
    letibot_metrics::now_ms() as i64
}
