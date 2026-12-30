//! The gate: the target's own `## Merge gate`, run with a deadline, in a process group, and
//! killable - each step `sh -c <step>` in a new process group writing to a file, killed on
//! the deadline, the daemon's stop, or a lost lease.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use letibot_tokencore::store::{MergeGateOutcome, MergeGateStep};
use std::sync::Arc;

use letibot_tools::exec::memory::{Amount, Ask, Meminfo};
use letibot_tools::exec::{MemoryUse, SiblingScope, join_script, raise_oom_score};
use letibot_tools::gatekeeper::Tier;
use letibot_transcript::text::bytes_head;

use super::gate_tick::{self, Tick};
use super::git;

/// Thirty minutes. A gate that is still running then is killed and
/// its row is `timed_out`, an outcome of its own. It is the STEPS' budget: armed when the first
/// step's command starts ([`GateControl::arm_at_step`]), not when the run is made.
pub const GATE_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// The run's own bound on its SETUP - the scratch, the step's cgroup, the io budget, the spawn -
/// measured apart from [`GATE_DEADLINE`] (R748). A loaded box can take seconds on a `systemd`
/// scope that a healthy box takes milliseconds, and that belongs to the setup's bound: letting it
/// eat the steps' budget made a gate time out before its first step's first line. Ten minutes:
/// no honest setup takes that long, and one that hangs is ended rather than holding the
/// repository's one gate slot for ever.
pub const GATE_SETUP_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// The box's gate lock: `LETIBOT_GATE_LOCK`, else `/build/gate.lock` on a box that has `/build` -
/// the file `scripts/gate-at.sh` takes, so a queue gate and a hand-run gate never run at once.
pub fn box_gate_lock() -> Option<PathBuf> {
    match std::env::var_os("LETIBOT_GATE_LOCK") {
        Some(p) if !p.is_empty() => Some(PathBuf::from(p)),
        _ => {
            Some(PathBuf::from("/build/gate.lock")).filter(|p| p.parent().is_some_and(Path::is_dir))
        }
    }
}

/// Wait for the box's gate lock, polling so that a stop or a lost lease ends the wait. The lock
/// is held while the returned file is open.
pub fn wait_for_box_lock(
    path: &Path,
    stop: &AtomicBool,
    alive: &dyn Fn() -> bool,
) -> Result<std::fs::File, GateRun> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(|e| GateRun {
            steps: vec![],
            verdict: GateVerdict::Infra(format!(
                "the box's gate lock {} could not be opened: {e}",
                path.display()
            )),
        })?;
    let mut said = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(GateRun {
                    steps: vec![],
                    verdict: GateVerdict::Infra(format!(
                        "the box's gate lock {} could not be taken: {e}",
                        path.display()
                    )),
                });
            }
        }
        if stop.load(Ordering::Relaxed) || !alive() {
            return Err(GateRun {
                steps: vec![],
                verdict: GateVerdict::Stopped(format!(
                    "stopped while waiting for the box's gate lock {}",
                    path.display()
                )),
            });
        }
        if !said {
            eprintln!(
                "  merge queue: waiting for the box's gate lock {}",
                path.display()
            );
            said = true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The environment variable the gate's builds are pointed with - `<worktree>/target`, so a branch
/// is never judged with another tree's artifacts.
pub const GATE_TARGET_DIR: &str = "CARGO_TARGET_DIR";

/// The variable a step's scratch space is pointed with: a directory of the gate's own under
/// [`GATE_TMP_ROOT`], one per run, never the daemon's `TMPDIR` - a tmpfs write is shmem charged to
/// the step's own cgroup, so a step would pay for itself out of the memory it is measured against.
pub const GATE_TMPDIR: &str = "TMPDIR";

/// The box's directory the gate's per-run scratch directories live in: on the root filesystem (page
/// cache, not shmem - see [`GATE_TMPDIR`]) and short, because this workspace's tests derive AF_UNIX
/// socket paths from `std::env::temp_dir` and a `sun_path` is 108 bytes including its NUL.
pub const GATE_TMP_ROOT: &str = "/var/tmp/letibot-gate";

/// How much of the landing tree's name a run's directory carries - enough that a leftover is
/// diagnosable; the rest of the byte budget goes to the run's number, keeping the path inside the
/// 46 bytes a root may spend.
const GATE_TMP_NAME_CHARS: usize = 16;

/// How many run names a scratch may find held before the run gives up on making one.
const GATE_TMP_TRIES: usize = 1000;

/// The variable that bounds a step's build: how many jobs the gate's cap pays for, rather than
/// letting cargo guess from the core count. See [`build_jobs`].
pub const GATE_BUILD_JOBS: &str = "CARGO_BUILD_JOBS";

/// How many jobs a queue gate's build gets when nothing else says: the same default
/// `scripts/gate-at.sh` writes, so cargo cannot raise it to the core count (32 on lab2x1).
pub const GATE_DEFAULT_JOBS: usize = 8;

/// nextest's and libtest's own bounds on test parallelism, kept at the gate's jobs cap so a gate
/// does not run a whole suite at the core count.
pub const GATE_NEXTEST_THREADS: &str = "NEXTEST_TEST_THREADS";
pub const GATE_RUST_TEST_THREADS: &str = "RUST_TEST_THREADS";

/// A gate step's low relative io weight in its own cgroup (the default is 100).
pub const GATE_IO_WEIGHT: &str = "10";

/// The hard io.max write budget a gate step gets on the disk it writes: the root disk a gate's
/// target and its scratch live on must not be saturated by a compile, or the model server's log
/// stalls with it.
pub const GATE_IO_MAX_WBPS: u64 = 64 << 20;
pub const GATE_IO_MAX_WIOPS: u64 = 1000;

/// One rustc job per this much of the step's cap: a workspace build runs at roughly 0.7–0.8 GiB per
/// job, and 2 GiB leaves room for the linker and the test run that follow in the same step.
pub const GATE_JOB_MEMORY: u64 = 2 << 30;

/// The most a step's row may carry - the excerpt *and* the note appended after it
/// ([`StepMemory::evidence`]), because a cap two writers spend separately is not a cap. The row is
/// what failed, then the end. See [`excerpt`].
pub const EVIDENCE_BYTES: usize = 4_096;

/// The room the row keeps for the note [`StepMemory::evidence`] appends after the excerpt - that
/// sentence is not a fixed size (with no scope of its own the daemon NAMES the cgroup it shares), so
/// the room is taken before the tail is cut and [`judge`] clips the note to it.
const NOTE_BYTES: usize = 512;

/// The most of a step's output the excerpt may take - [`EVIDENCE_BYTES`] less the note and the
/// newline before it; the cap [`read_excerpt`] hands [`excerpt`].
const EXCERPT_BYTES: usize = EVIDENCE_BYTES - NOTE_BYTES - 1;

/// The marker of an INSTALL step - run after the push, never before it: a landing that
/// installed first installed code that was not on the target when the push failed.
pub const INSTALL_MARK: &str = "install-gate-build";

/// A gate step's cap when `[memory] gate` says nothing: half of what is free when the gate starts
/// the other half staying for the daemon. A fraction, not a size - half of what is free shrinks
/// exactly when the box is busiest.
pub const GATE_MEMORY_DEFAULT: Amount = Amount::Fraction(0.5);

/// What a target's evidence (or a branch's row) leads with when its step was killed before it
/// judged the code - at the gate's cap or by a signal from outside. Read like
/// [`super::setup::GATE_SETUP_FAILED`]: the tip is UNJUDGED, not red.
pub const GATE_KILLED: &str = "the gate's step was killed before it could judge the code";

/// What the evidence leads with when the step could not judge the code because the
/// apparatus it DEMANDS is not on the machine it ran on - twenty-one targets failing with
/// one sentence is a fact about the MACHINE, and a gate that reds for that is a gate whose
pub const APPARATUS_ABSENT: &str = "the gate could not run here";

/// What the evidence leads with when the gate box has not got a tool a step runs - `gate box
/// `<host>` lacks …`. The queue writes it `blocked`: a fact about the machine, never a red tip.
pub const GATE_BOX_LACKS: &str = "gate box ";

/// A count and its noun, spelled: `1 process`, `3 processes`. The number is in hand when the row
/// is written, and a row is read by a person and by a model, so `process(es)` is a placeholder
/// standing where a word belongs.
pub(super) fn many(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// What a step killed at the gate's cap is said to be - the cap, the peak, how it was known
/// and the line that raises it.
pub(crate) fn killed_at_cap_words(step: &str, clause: &str, how: &str, leftover: usize) -> String {
    let left = if leftover > 0 {
        format!(
            " {} were still running in it when it ended.",
            many(leftover, "process", "processes")
        )
    } else {
        String::new()
    };
    format!(
        "{GATE_KILLED}: `{step}` was KILLED at the gate's memory cap ({clause}) — {how}.{left} It \
         ran out of the memory the gate gives a step, which says nothing about the code: the tip \
         is UNJUDGED, not red. Raising the cap is the operator's call — tell them; gate the tip \
         again once they have"
    )
}

/// Where the gate's cap comes from. A lock, not a `OnceLock`: the number must be readable when the gate starts, and a later [`set_gate_memory`] must not be dropped.
enum CapSource {
    /// A value somebody decided: a fixture, or a caller with no file to read.
    Fixed(Ask),
    /// The operator's `providers.toml`, re-read at every ask ([`gate_memory`]). `last` is the newest cleanly read value, kept when the file goes bad. `said` is the refusal already printed, so it is not repeated each pass.
    File {
        path: PathBuf,
        last: Ask,
        said: Option<String>,
    },
}

static GATE_MEMORY: std::sync::Mutex<Option<CapSource>> = std::sync::Mutex::new(None);

fn cap_source() -> std::sync::MutexGuard<'static, Option<CapSource>> {
    GATE_MEMORY.lock().unwrap_or_else(|e| e.into_inner())
}

/// The gate's cap as a VALUE - and a second call takes effect, which is the whole point of the lock.
/// A caller holding the operator's file wants [`set_gate_memory_from_file`] instead.
pub fn set_gate_memory(ask: Ask) {
    *cap_source() = Some(CapSource::Fixed(ask));
}

/// The gate's cap from `providers.toml`: parsed now so a malformed value is refused at start with a sentence naming the file, then re-read at every gate.
/// The `Err` is why a `set` cannot take effect, reported by the caller (`cli.rs`).
pub fn set_gate_memory_from_file(path: &Path) -> Result<Ask, String> {
    let ask = gate_memory_in(path)?;
    *cap_source() = Some(CapSource::File {
        path: path.to_path_buf(),
        last: ask,
        said: None,
    });
    Ok(ask)
}

/// `[memory] gate` as `path` writes it - [`Ask::Default`] (half of what is free when the gate starts)
/// when the file says nothing about it, and an `Err` naming the file when what it says is not an
/// amount of memory.
pub fn gate_memory_in(path: &Path) -> Result<Ask, String> {
    let section = letibot_provider::memory(Some(path));
    Ask::parse(section.gate.as_deref())
        .map_err(|e| format!("[memory] gate in {}: {e}", path.display()))
}

/// The gate's cap in force now: the file's `[memory] gate` if armed ([`set_gate_memory_from_file`]), else [`set_gate_memory`]'s value, else [`GATE_MEMORY_DEFAULT`].
/// [`LocalGate::run`] asks once per gate.
pub fn gate_memory() -> Ask {
    let mut slot = cap_source();
    match slot.as_mut() {
        None => Ask::Default,
        Some(CapSource::Fixed(ask)) => *ask,
        Some(CapSource::File { path, last, said }) => match gate_memory_in(path) {
            Ok(ask) => {
                *last = ask;
                *said = None;
                ask
            }
            Err(why) => {
                if said.as_deref() != Some(why.as_str()) {
                    eprintln!(
                        "harnessd: {why} — the gate keeps {} until that line parses, and reads it \
                         again at the next gate",
                        ask_words(*last)
                    );
                    *said = Some(why.clone());
                }
                *last
            }
        },
    }
}

/// An [`Ask`] as a person reads it - the number a refusal about the file says still stands.
fn ask_words(ask: Ask) -> String {
    match ask {
        Ask::Default => "half of what is free when the gate starts".to_string(),
        Ask::Uncapped => "no cap at all".to_string(),
        Ask::Amount(a) => a.to_string(),
    }
}

static GATE_HOST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn gate_host_slot() -> std::sync::MutexGuard<'static, Option<String>> {
    GATE_HOST.lock().unwrap_or_else(|e| e.into_inner())
}

/// `[queue] gate_host` / `--gate-host`: the declared host the gate's steps run on, `None` for this machine. Read at every gate for [`set_gate_memory`]'s reason. An empty name is `None`.
/// No file is re-read: the flag wins over `leticode.toml` and a re-read would undo it.
pub fn set_gate_host(host: Option<String>) {
    *gate_host_slot() = host.map(|h| h.trim().to_string()).filter(|h| !h.is_empty());
}

/// The host the gate runs on, or `None` for this machine - [`set_gate_host`]'s value.
pub fn gate_host() -> Option<String> {
    gate_host_slot().clone()
}

/// The gate's poll interval when `[queue] gate_poll_seconds` says nothing: five seconds, which is
/// also the step's heartbeat ([`super::gate_tick::TICK`]) - each poll is what tells the step's
/// watchdog the daemon is still there.
pub const GATE_POLL_DEFAULT: std::time::Duration = std::time::Duration::from_secs(5);

/// The longest `gate_poll_seconds` may be: one wait plus a poll's own bound (`gate_host::POLL_BOUND`)
/// has to fit inside the watchdog's window (`gate_tick::Tick::default`), or a slow host's healthy step
/// ends itself while its next poll is still in flight.
pub const GATE_POLL_LONGEST: std::time::Duration = std::time::Duration::from_secs(9);

static GATE_POLL: std::sync::Mutex<Option<std::time::Duration>> = std::sync::Mutex::new(None);

fn gate_poll_slot() -> std::sync::MutexGuard<'static, Option<std::time::Duration>> {
    GATE_POLL.lock().unwrap_or_else(|e| e.into_inner())
}

/// `[queue] gate_poll_seconds`: how long the gate waits between two polls of a step on a declared
/// host. Read at every gate for [`set_gate_memory`]'s reason. A zero keeps the default; the range
/// itself is the project file's to enforce ([`GATE_POLL_LONGEST`]).
pub fn set_gate_poll(every: std::time::Duration) {
    *gate_poll_slot() = (!every.is_zero()).then_some(every);
}

/// How long the gate waits between two polls - [`set_gate_poll`]'s value, else [`GATE_POLL_DEFAULT`].
pub fn gate_poll() -> std::time::Duration {
    gate_poll_slot().unwrap_or(GATE_POLL_DEFAULT)
}

// ===== The step running now, and the tail of its log =====

/// How much of a running step's log a snapshot reads - 4 KiB from the END, so a `cargo test` that
/// has written forty megabytes costs the same as one that has written forty bytes.
pub const TAIL_BYTES: u64 = 4 * 1024;

/// How many lines of it are kept - a pane's detail, not a log viewer.
pub const TAIL_LINES: usize = 40;

/// One gate's landing worktree, the repository it gates, and the step in it - if any.
struct Watched {
    worktree: PathBuf,
    repository: String,
    /// When the gate's thread took the run up - the base of the setup's own bound, so a gate
    /// waiting for the box's lock is measured from the lock and not from the pass that published
    /// it. 0 before [`watch_begun`].
    begun_ms: u64,
    step: Option<Running>,
}

/// A step that is running: what it is, which of how many, when it started, and where its output is
/// going. The log's path is here and nowhere else - [`tempfile_in`] makes it per step and deletes it
/// when the step ends.
struct Running {
    command: String,
    /// 1-based, as a person counts steps.
    step: usize,
    of: usize,
    started_ms: u64,
    log: PathBuf,
    /// The process group of the step, once it has spawned.
    pid: u32,
}

/// Every landing worktree a gate is (or was last) running in - one process-wide list, because the
/// reader is a different thread from the writer: the queue's worker starts a gate on a thread of
/// its own, and a head's `Queues` request builds the snapshot on the server's thread.
static WATCHED: std::sync::Mutex<Vec<Watched>> = std::sync::Mutex::new(Vec::new());

fn watched() -> std::sync::MutexGuard<'static, Vec<Watched>> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Which repository a landing worktree is gating - one call from the queue's worker before the gate
/// starts ([`super::serve::RepoQueue::start_gate`]). The gate knows nothing about rows; this is the
/// one fact that lets a snapshot answer *which row's step is this?*
pub fn watch(worktree: &Path, repository: &str) {
    let mut all = watched();
    if let Some(w) = all.iter_mut().find(|w| w.worktree == worktree) {
        w.repository = repository.to_string();
        // A new run: the worker reads its bounds from this table, and the previous run's begun
        // instant or step must not be the new run's clock.
        w.begun_ms = 0;
        w.step = None;
        return;
    }
    all.push(Watched {
        worktree: worktree.to_path_buf(),
        repository: repository.to_string(),
        begun_ms: 0,
        step: None,
    });
}

/// The gate's thread has taken the run up: the box's lock is held and the setup begins. The
/// worker measures the setup's own bound ([`GATE_SETUP_DEADLINE`]) from here - the wait for the
/// lock is the box's and nobody's deadline - and the steps' budget is armed later still, at the
/// first step's own spawn ([`GateControl::arm_at_step`]).
pub fn watch_begun(worktree: &Path) {
    let mut all = watched();
    if let Some(w) = all.iter_mut().find(|w| w.worktree == worktree) {
        w.begun_ms = now_ms();
    }
}

/// When `repository`'s gate thread took its run up, 0 while it has not.
pub fn begun_ms(repository: &str) -> u64 {
    let all = watched();
    all.iter()
        .find(|w| w.repository == repository)
        .map(|w| w.begun_ms)
        .unwrap_or(0)
}

/// The step `worktree`'s gate has started - called by both machines' step loops, so a local gate
/// and a host gate answer the pane's question the same way (a host gate streams its step back into
/// the same local log, so the tail is the same read either way).
pub(super) fn watch_step(worktree: &Path, command: &str, step: usize, of: usize, log: &Path) {
    let mut all = watched();
    if let Some(w) = all.iter_mut().find(|w| w.worktree == worktree) {
        w.step = Some(Running {
            command: command.to_string(),
            step,
            of,
            started_ms: now_ms(),
            log: log.to_path_buf(),
            pid: 0,
        });
    }
}

/// Publish the process group the step now owns, so a stop from another process can kill it.
pub(super) fn watch_pid(worktree: &Path, pid: u32) {
    let mut all = watched();
    if let Some(w) = all.iter_mut().find(|w| w.worktree == worktree)
        && let Some(step) = w.step.as_mut()
    {
        step.pid = pid;
    }
}

/// The process group of the step `repository` is running now, or 0 when it is between steps.
pub fn running_pid(repository: &str) -> u32 {
    let all = watched();
    all.iter()
        .find(|w| w.repository == repository)
        .and_then(|w| w.step.as_ref())
        .map(|r| r.pid)
        .unwrap_or(0)
}

/// The step ended (however it ended) - the worktree has no step running any more.
fn ended(worktree: &Path) {
    let mut all = watched();
    if let Some(w) = all.iter_mut().find(|w| w.worktree == worktree) {
        w.step = None;
    }
}

/// Clears the step on every return path out of a step, including a panic: a stale entry would tell
/// a pane that a step has been running for ever.
pub(super) struct RunningFor<'a>(&'a Path);

impl Drop for RunningFor<'_> {
    fn drop(&mut self) {
        ended(self.0);
    }
}

/// The guard a step holds for as long as it runs - see [`RunningFor`].
pub(super) fn step_guard(worktree: &Path) -> RunningFor<'_> {
    RunningFor(worktree)
}

/// What a `gating` row's detail reads: the step, of how many, since when, and the end of its
/// output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningGate {
    pub command: String,
    pub step: usize,
    pub of: usize,
    pub started_ms: u64,
    pub tail: String,
    /// Every byte the step has written, so *the tail has not moved* can be told apart from *the
    /// step is quiet between lines*.
    pub log_bytes: u64,
    /// When the log last grew, in Unix ms - its own mtime, which is the instant the step's last
    /// byte landed, so one read says *this is still going* where the bytes alone cannot.
    pub wrote_ms: Option<u64>,
}

/// The step `repository`'s gate is running, and the tail of its log - `None` when no gate is running
/// for it, which is the honest answer for a row that is not `gating`.
pub fn running(repository: &str) -> Option<RunningGate> {
    let (command, step, of, started_ms, log) = {
        let all = watched();
        let w = all.iter().find(|w| w.repository == repository)?;
        let running = w.step.as_ref()?;
        (
            running.command.clone(),
            running.step,
            running.of,
            running.started_ms,
            running.log.clone(),
        )
    };
    let (tail, log_bytes) = tail_of(&log);
    Some(RunningGate {
        command,
        step,
        of,
        started_ms,
        tail,
        log_bytes,
        wrote_ms: written_at(&log),
    })
}

/// When a log last grew, in Unix ms - the one fact that separates a step that is working from a step
/// that is waiting for something.
fn written_at(log: &Path) -> Option<u64> {
    let t = std::fs::metadata(log).ok()?.modified().ok()?;
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// The end of a log, bounded twice - at most [`TAIL_BYTES`] read (a seek, so the file's size costs
/// nothing to skip) and at most [`TAIL_LINES`] lines kept. This is the only place the pane's side
/// reads a step's output, and it never reads more than that.
fn tail_of(log: &Path) -> (String, u64) {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(log) else {
        return (String::new(), 0);
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let from = len.saturating_sub(TAIL_BYTES);
    let mut buf = Vec::with_capacity(TAIL_BYTES as usize);
    if f.seek(SeekFrom::Start(from)).is_err()
        || f.by_ref().take(TAIL_BYTES).read_to_end(&mut buf).is_err()
    {
        return (String::new(), len);
    }
    let text = String::from_utf8_lossy(&buf);
    // A read that began mid-line begins mid-word: the first line is dropped rather than drawn as
    // the step's first words, which it is not.
    let body = if from > 0 {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        text.as_ref()
    };
    let lines: Vec<&str> = body.lines().collect();
    let from_line = lines.len().saturating_sub(TAIL_LINES);
    let mut tail = lines[from_line..].join("\n");
    if from > 0 || from_line > 0 {
        tail.insert_str(
            0,
            &format!(
                "… [the step has written {}; what follows is its last {}]\n",
                many(len as usize, "byte", "bytes"),
                many(lines.len() - from_line, "line", "lines")
            ),
        );
    }
    // The reported count is stat'ed AFTER the read, so it is never older than the tail: a write
    // between the two must not leave the count saying 4 while the tail already shows `three`
    // - "the tail grew" is then told by the count, not contradicted by it.
    let len = f.metadata().map(|m| m.len()).unwrap_or(len);
    (tail, len)
}

/// Where a run's steps go, decided once per run: a cgroup of their own (with the cap, or `None` for
/// `uncapped`), or the daemon's own cgroup as before and why.
#[derive(Debug, Clone, PartialEq)]
enum Placement {
    Scoped(Option<u64>),
    Unscoped(String),
}

/// `cap` is [`intended_cap`] of the same `ask`, resolved once by the caller: the cgroup and the
/// step's build are bounded by one number.
fn placement(ask: Ask, cap: Option<u64>) -> Placement {
    if let Err(why) = letibot_tools::exec::delegate_memory() {
        return Placement::Unscoped(why.clone());
    }
    if ask == Ask::Uncapped {
        return Placement::Scoped(None);
    }
    match cap {
        Some(bytes) => Placement::Scoped(Some(bytes)),
        None => Placement::Unscoped(
            "`/proc/meminfo` could not be read, so a fraction of what is free means nothing".into(),
        ),
    }
}

/// The memory the gate means to give a step, in bytes - the `Ask` resolved without needing a cgroup
/// so the same number caps the step and bounds its build ([`StepEnv`]). `uncapped` is `None`, and so
/// is a fraction of what is free when `/proc/meminfo` cannot be read.
fn intended_cap(ask: Ask) -> Option<u64> {
    let amount = match ask {
        Ask::Uncapped => return None,
        Ask::Default => GATE_MEMORY_DEFAULT,
        Ask::Amount(a) => a,
    };
    match amount {
        Amount::Bytes(b) => Some(b),
        a => Meminfo::read().map(|m| a.resolve(m.available)),
    }
}

/// How many rustc jobs the cap pays for: one per [`GATE_JOB_MEMORY`], never fewer than one
/// and never more than the cores this process may use; `None` (uncapped) leaves cargo's own
/// default standing.
pub fn build_jobs(cap: Option<u64>) -> Option<usize> {
    let cap = cap?;
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let by_memory = (cap / GATE_JOB_MEMORY).max(1);
    Some(by_memory.min(cores as u64) as usize)
}

/// What the gate tells a step about itself - the tree's `target/`, the run's scratch directory
/// ([`GateScratch`]) and the build's parallelism from the cap. One struct because the three are one
/// decision about what memory and disk a step may use, and a step must be given them together.
struct StepEnv {
    target: PathBuf,
    tmp: PathBuf,
    /// `None` when the gate is `uncapped`: no number to give, so cargo's own default stands.
    jobs: Option<usize>,
    /// The commit this run is compared against and the paths that changed since - so a project's
    /// step can scope itself (`cargo nextest -E 'rdeps(...)'`, `go test` on the packages touched).
    subject: GateSubject,
}

impl StepEnv {
    /// One step's environment, for a run whose scratch is already made ([`GateScratch`]).
    fn for_run(
        worktree: &Path,
        scratch: &Path,
        cap: Option<u64>,
        subject: &GateSubject,
        max_jobs: Option<usize>,
    ) -> StepEnv {
        let jobs = match max_jobs {
            Some(max) => Some(build_jobs(cap).map_or(max, |j| j.min(max))),
            None => build_jobs(cap),
        };
        StepEnv {
            target: gate_target_dir(worktree),
            tmp: scratch.to_path_buf(),
            jobs,
            subject: subject.clone(),
        }
    }

    /// Point a step's command at the tree's `target/`, at its own scratch, at the parallelism its
    /// cap pays for, and at what this run changed.
    fn apply(&self, cmd: &mut Command) {
        cmd.env(GATE_TARGET_DIR, &self.target);
        cmd.env(GATE_TMPDIR, &self.tmp);
        if let Some(jobs) = self.jobs {
            cmd.env(GATE_BUILD_JOBS, jobs.to_string());
        }
        let threads = self
            .jobs
            .unwrap_or(GATE_DEFAULT_JOBS)
            .min(GATE_DEFAULT_JOBS);
        cmd.env(GATE_NEXTEST_THREADS, threads.to_string());
        cmd.env(GATE_RUST_TEST_THREADS, threads.to_string());
        cmd.env(GATE_BASE_ENV, &self.subject.base);
        match self.subject.changed_file(&self.tmp) {
            Ok(path) => {
                cmd.env(GATE_CHANGED_ENV, path);
            }
            // A list nobody could write is said, not passed off as "nothing changed": a step that
            // reads the file and finds it missing refuses, which is the honest answer.
            Err(why) => eprintln!("  merge queue: the gate's changed-path list: {why}"),
        }
    }
}

/// `LETIBOT_GATE_BASE`: the commit a gate's steps are compared against - the target tip a branch
/// was rebased onto, or the last tip the target's own gate judged.
pub const GATE_BASE_ENV: &str = "LETIBOT_GATE_BASE";

/// `LETIBOT_GATE_CHANGED`: a file listing the paths this run changed, one per line.
pub const GATE_CHANGED_ENV: &str = "LETIBOT_GATE_CHANGED";

/// The name of the changed-path list inside a run's scratch.
const CHANGED_FILE: &str = "changed.txt";

/// What a run is compared against: the commit it is judged against, and the paths that changed
/// since. An empty `base` and an empty list is a run nobody could work them out for, which is what
/// a gate by hand passes when it has neither.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GateSubject {
    pub base: String,
    pub changed: Vec<String>,
}

impl GateSubject {
    /// The subject of a run at `at` compared against `base`. A `base` git cannot answer for (a
    /// target that was rewritten, a shallow tree) leaves the list empty rather than failing the
    /// gate: the steps still run, and one that needs the list says so itself.
    pub fn of(repo: &Path, base: &str, at: &str) -> GateSubject {
        let from = match base.trim().is_empty() {
            true => format!("{at}^"),
            false => base.trim().to_string(),
        };
        let changed = git::git(repo, &["diff", "--name-only", &from, at])
            .map(|out| {
                out.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        GateSubject {
            base: base.trim().to_string(),
            changed,
        }
    }

    /// Write the list into `dir` and answer where it went.
    pub fn changed_file(&self, dir: &Path) -> Result<PathBuf, String> {
        let path = dir.join(CHANGED_FILE);
        let mut text = String::new();
        for p in &self.changed {
            text.push_str(p);
            text.push('\n');
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }

    /// The same two facts as a shell prelude, for a step that runs where this process's environment
    /// does not reach - a declared host's launcher, a firecode VM. `sq`-free: the caller quotes.
    pub fn prelude(&self, changed_at: &str) -> String {
        let mut out = format!("export {}='{}'\n", GATE_BASE_ENV, self.base);
        out.push_str("printf '%s\\n'");
        for p in &self.changed {
            out.push_str(&format!(" '{p}'"));
        }
        out.push_str(&format!(" > '{changed_at}'\n"));
        out.push_str(&format!("export {}='{changed_at}'\n", GATE_CHANGED_ENV));
        out
    }
}

/// What a step's memory did, for its row.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum StepMemory {
    /// Its own cgroup's counters.
    Used(MemoryUse),
    /// It ran in the daemon's cgroup, and why.
    Uncapped(String),
    /// It ran on a declared host (`mergequeue::gate_host`), where this daemon makes no cgroup and so
    /// has no peak, cap or count to report. Not `Uncapped` because the sentence must not claim a
    /// cgroup it never looked at.
    Elsewhere(String),
    /// It never started, or the counters could not be read.
    Unknown,
}

/// How close to its cap a step's peak has to be for a red step that showed no failing code to be read
/// as killed at the cap - 95%. The kernel's `oom_kill` count is the proof and is read first; this is
/// the second reading, for a cargo that died with its rustc's still compiling.
pub const NEAR_CAP_PERCENT: u64 = 95;

/// How the step's leader ended - its own exit code, or the signal that ended it. Kept on the row
/// because a cargo killed by `SIGKILL` says nothing on its way out, and a red step whose exit is not
/// recorded cannot be told from a red step that judged the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepExit {
    Code(i32),
    Signal(i32),
}

impl StepExit {
    fn of(status: std::process::ExitStatus) -> StepExit {
        use std::os::unix::process::ExitStatusExt;
        match (status.code(), status.signal()) {
            (Some(c), _) => StepExit::Code(c),
            (None, Some(s)) => StepExit::Signal(s),
            (None, None) => StepExit::Code(-1),
        }
    }

    fn clause(&self) -> String {
        match self {
            StepExit::Code(c) => format!("exit code {c}"),
            StepExit::Signal(s) => format!("killed by signal {s}{}", signal_name(*s)),
        }
    }
}

fn signal_name(s: i32) -> &'static str {
    match s {
        libc::SIGKILL => " (SIGKILL)",
        libc::SIGTERM => " (SIGTERM)",
        libc::SIGINT => " (SIGINT)",
        libc::SIGSEGV => " (SIGSEGV)",
        libc::SIGABRT => " (SIGABRT)",
        libc::SIGBUS => " (SIGBUS)",
        _ => "",
    }
}

/// Why a step that did not pass did not pass - the classifier between *the code is red* and *the gate
/// could not judge it*.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedCause {
    /// The step judged the code and it failed.
    Code,
    /// The step ran out of the gate's memory: the kernel killed in it at the cap, or it died
    /// within [`NEAR_CAP_PERCENT`] of the cap without the code ever failing. The words say which.
    KilledAtCap(String),
    /// The step's leader was killed by a signal from outside the gate, far from its cap, before
    /// any code failed.
    KilledBySignal(i32),
    /// The step demanded apparatus this machine does not have - `LETIBOT_REQUIRE_APPARATUS=1` refused
    /// a skip, and the refusal is the whole of what the step says went wrong. The string is the
    /// apparatus in the tree's own words: nothing was judged about the code.
    ApparatusAbsent(String),
}

/// The apparatus a step's refusals name, or `None` when the step is not that refusal. `refused` is
/// the file `letibot_tokencore::apparatus` appends to (`LETIBOT_APPARATUS_REFUSALS`), never the
/// output's words, so a failing test that quotes them is red. Every panic needs its refusal.
fn apparatus_absent(out: &str, refused: &str) -> Option<String> {
    let lines: Vec<&str> = refused
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() || lines.len() < out.matches("panicked at").count() {
        return None;
    }
    let elsewhere = super::setup::step_words(out).any(|l| {
        let t = l.trim_start();
        t.starts_with("error[")
            || t.starts_with("error: could not compile")
            || t.starts_with("Diff in ")
    });
    if elsewhere {
        return None;
    }
    // One per line, because an apparatus NAME has commas and semicolons of its own.
    let mut said: Vec<String> = Vec::new();
    for what in lines {
        if !said.iter().any(|s| s == what) {
            said.push(what.to_string());
        }
    }
    Some(said.join("\n"))
}

/// What a step that demanded absent apparatus is said to be - the machine, what it has not got, and
/// the two ways out. Never *red*: the code was not read.
pub(crate) fn apparatus_absent_words(step: &str, what: &str, machine: Option<&str>) -> String {
    let here = match machine {
        Some(h) => format!("`{h}`"),
        None => "this machine".to_string(),
    };
    // One thing missing reads as one sentence ("the gate could not run here: a cgroup v2 subtree …
    // is not on `lab2x1`"); several read as a list, because "A; B is not" is not English.
    let names: Vec<&str> = what.split('\n').collect();
    let absent = match names.as_slice() {
        [one] => format!("{one} is not on {here}"),
        many => format!("these are not on {here}: {}", many.join("; ")),
    };
    format!(
        "{APPARATUS_ABSENT}: {absent}, and `{step}` demands it \
         (`LETIBOT_REQUIRE_APPARATUS=1`), so the step refused to skip and nothing it would have \
         judged was judged. This is a fact about the MACHINE and not about the code: the tip is \
         UNJUDGED, not red, and the queue is not halted by it. Either provision the machine — \
         `letibot_tokencore::apparatus` names each thing and what supplies it — or run the gate \
         on a machine that has it. A skip is not a pass, so no gate takes the demand off"
    )
}

/// What a gate box without a tool a step runs is said to be - the box, the tool and the step that
/// runs it. Never *red*: no step was started, so no code was read. The gate installs nothing.
pub(crate) fn tool_absent_words(host: &str, lacking: &[String], steps: &[String]) -> String {
    // One clause per tool, naming the first step that runs it: a box is fixed a tool at a time.
    let what: Vec<String> = lacking
        .iter()
        .map(|t| {
            steps
                .iter()
                .find(|s| {
                    super::gate_host::tools_of(std::slice::from_ref(s))
                        .iter()
                        .any(|n| n == t)
                })
                .map(|s| format!("`{t}` (run by `{s}`)"))
                .unwrap_or_else(|| format!("`{t}`"))
        })
        .collect();
    let lacks = match what.as_slice() {
        [one] => format!("lacks {one}"),
        many => format!("lacks {}", many.join(" and ")),
    };
    format!(
        "{GATE_BOX_LACKS}`{host}` {lacks}, so no step was started and nothing was judged. This is a \
         fact about the MACHINE and not about the code: the tip is UNJUDGED, not red, and the queue \
         is not halted by it. Install the tool on that machine and `/queue regate`, or run the gate \
         on a machine that has it (`[queue] gate_host`); the gate installs nothing"
    )
}

/// The signal a kill in the OUTPUT names, rather than a verdict: cargo's own sentence for a child
/// (a rustc, a test binary) that a signal ended.
fn shown_kill(out: &str) -> Option<i32> {
    for (marker, sig) in [
        ("(signal: 9, SIGKILL", libc::SIGKILL),
        ("(signal: 15, SIGTERM", libc::SIGTERM),
    ] {
        if out.contains(marker) {
            return Some(sig);
        }
    }
    None
}

/// Whether the output shows a kill rather than a verdict - see [`shown_kill`].
fn shows_a_kill(out: &str) -> bool {
    shown_kill(out).is_some()
}

/// Output that carries a verdict of its own, which a kill elsewhere in the same run cannot take
/// away: a rustc diagnostic or a failing test, as opposed to cargo's report that one child it ran
/// did not succeed - the very lines a killed child makes cargo print.
fn shows_a_verdict(out: &str) -> bool {
    super::setup::step_words(out).any(|l| {
        let t = l.trim_start();
        t.starts_with("error[")
            || t.starts_with("test result: FAILED")
            || t.contains("panicked at")
            || t.starts_with("Diff in ")
            || t.starts_with("failures:")
    })
}

/// Read a red step ([`RedCause`]). Pure, so the measured case is a unit test: `exit` is how the
/// leader ended, `memory` what its cgroup's counters said, `out` the end of its output.
fn red_cause(out: &str, exit: StepExit, memory: &StepMemory, refused: &str) -> RedCause {
    let code_failed = super::setup::shows_code_failing(out) && !shows_a_kill(out);
    match memory {
        StepMemory::Used(u) if u.cap.is_some() && u.killed_at_cap() => {
            return RedCause::KilledAtCap(format!(
                "the kernel killed {} inside it at the cap",
                many(u.oom_kills as usize, "process", "processes")
            ));
        }
        StepMemory::Used(u) if !code_failed && u.near_cap() => {
            // .F10: no percent and no gaps - the words are what reaches a reviewer.
            return RedCause::KilledAtCap(format!(
                "it died near its memory cap ({}) with no failing code in its output — out of \
                 memory, not a verdict",
                exit.clause()
            ));
        }
        _ => {}
    }
    // The machine's absence, before the code's - a `LETIBOT_REQUIRE_APPARATUS` refusal is a PANIC, and
    // [`super::setup::shows_code_failing`] reads `panicked at` as the code failing, so this order is
    // the whole of the fix.
    if let Some(what) = apparatus_absent(out, refused) {
        return RedCause::ApparatusAbsent(what);
    }
    // A child killed far from the cap (the OOM killer took a rustc) leaves cargo with its own code and the kill in the output, so the output's signal is the answer.
    // Unless the output also shows code failing: no kill beside it removes that verdict.
    if !shows_a_verdict(out)
        && let Some(sig) = shown_kill(out)
    {
        return RedCause::KilledBySignal(sig);
    }
    match exit {
        StepExit::Signal(s) if !code_failed => RedCause::KilledBySignal(s),
        _ => RedCause::Code,
    }
}

/// The gate's evidence as a model reads it : the `[gate memory: …]` line is dropped unless
/// the step was killed at its cap or came near it. The row keeps it for the operator; the model is
/// not handed peaks to size work by.
pub fn for_the_model(evidence: &str) -> String {
    evidence
        .lines()
        .filter(|l| {
            !l.starts_with("[gate memory: ") || l.contains("KILLED") || l.contains("near its cap")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

trait NearCap {
    fn near_cap(&self) -> bool;
}

impl NearCap for MemoryUse {
    fn near_cap(&self) -> bool {
        self.cap.is_some_and(|cap| {
            cap > 0 && self.peak.saturating_mul(100) >= cap.saturating_mul(NEAR_CAP_PERCENT)
        })
    }
}

impl StepMemory {
    fn killed_at_cap(&self) -> bool {
        matches!(self, StepMemory::Used(u) if u.cap.is_some() && u.killed_at_cap())
    }

    /// The line the row's evidence ends with.
    fn evidence(&self, leftover: usize, exit: Option<StepExit>) -> Option<String> {
        let mut line = match self {
            StepMemory::Used(u) if self.killed_at_cap() => format!(
                "[gate memory: KILLED at the gate's cap — {}; the kernel killed {} inside it. This \
                 is `[memory] gate` in providers.toml, not the code]",
                u.clause(),
                many(u.oom_kills as usize, "process", "processes")
            ),
            StepMemory::Used(u) if u.near_its_cap() => {
                format!("[gate memory: {} — near its cap]", u.clause())
            }
            StepMemory::Used(u) => format!("[gate memory: {}]", u.clause()),
            StepMemory::Uncapped(why) => {
                format!("[gate memory: uncapped — the step ran in the daemon's own cgroup: {why}]")
            }
            StepMemory::Elsewhere(host) => format!(
                "[gate memory: not measured — the step ran on `{host}`, where this daemon has no \
                 cgroup of its own]"
            ),
            StepMemory::Unknown => {
                let e = exit?;
                return Some(format!("[step: {}]", e.clause()));
            }
        };
        if let Some(e) = exit {
            line.push_str(&format!("\n[step: {}]", e.clause()));
        }
        if leftover > 0 {
            line.push_str(&format!(
                "\n[{} the step left running were killed with its cgroup]",
                many(leftover, "process", "processes")
            ));
        }
        Some(line)
    }
}

/// What the gate came to - four outcomes and not one, because *the branch is bad*, *nobody could tell
/// in time*, *the daemon stopped* and *the gate could not run* send a person to four different places.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerdict {
    /// Every step was green.
    Passed,
    /// A step was red: the branch (or the target) is bad. The step and the tail of its output.
    Failed(String),
    /// The deadline passed and the gate was killed - not `failed`.
    TimedOut(String),
    /// The daemon is stopping (or lost its lease): the gate was killed and judged nothing.
    Stopped(String),
    /// The gate could not run at all - a step that could not be spawned, an output file that
    /// could not be made. Infrastructure, not the branch.
    Infra(String),
}

/// One run: the rows (one per step, in order) and the verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRun {
    pub steps: Vec<MergeGateStep>,
    pub verdict: GateVerdict,
}

/// The controls a run is under - its deadline, the daemon's stop flag, and the heartbeat, which
/// answers `false` when the lease is gone (the gate is then killed: a daemon that does not own the
/// repository must not land into it).
pub struct GateControl<'a> {
    /// The instant this run must be finished by. The control is made with `now + budget`, and
    /// the runner re-arms it when the first step's command starts ([`Self::arm_at_step`]): the
    /// budget is the STEPS', and the setup before them - scratch, cgroup, io budget, spawn - is
    /// bounded by its own cap and eats none of it (R748).
    deadline: Cell<Instant>,
    /// When the first step's command started, in Unix ms, 0 before it: the deadline is armed once.
    /// Shared with the queue's worker, so both clocks run from the one instant.
    armed_ms: Arc<AtomicU64>,
    /// How much time the deadline is - `deadline` is the instant it falls on, and a sentence about a
    /// timeout has to name the BUDGET rather than leave a reader guessing which clock ran out: a poll
    /// on a declared host is bounded by seconds, and the step is bounded by this.
    pub budget: Duration,
    /// `[queue] gate_env`: variables every step is handed over the gate's own environment.
    pub gate_env: BTreeMap<String, String>,
    pub stop: &'a AtomicBool,
    pub alive: &'a dyn Fn() -> bool,
}

impl<'a> GateControl<'a> {
    /// A control whose budget starts now. A runner with a setup phase re-arms it at the first
    /// step's command ([`Self::arm_at_step`]); a runner without one keeps this deadline.
    pub fn new(budget: Duration, stop: &'a AtomicBool, alive: &'a dyn Fn() -> bool) -> Self {
        Self::shared(budget, stop, alive, Arc::default())
    }

    /// [`Self::new`] for a run somebody else minds: `armed_ms` is where they read that the budget
    /// has started. It must be 0.
    pub fn shared(
        budget: Duration,
        stop: &'a AtomicBool,
        alive: &'a dyn Fn() -> bool,
        armed_ms: Arc<AtomicU64>,
    ) -> Self {
        GateControl {
            deadline: Cell::new(Instant::now() + budget),
            armed_ms,
            budget,
            gate_env: BTreeMap::new(),
            stop,
            alive,
        }
    }

    /// Hand every step of this run the project's `[queue] gate_env`.
    pub fn with_gate_env(mut self, gate_env: BTreeMap<String, String>) -> Self {
        self.gate_env = gate_env;
        self
    }

    /// The first step's command is running: from now the run has its whole budget. Once a run -
    /// a later arm (the next step, a re-launch) leaves the deadline where the first step put it.
    pub fn arm_at_step(&self) {
        self.arm_at_step_at(Instant::now());
    }

    /// [`Self::arm_at_step`] on a clock the caller names: the seam a test proves the budget runs
    /// from the STEP and not from the making of the control without waiting for wall time.
    pub fn arm_at_step_at(&self, now: Instant) {
        if self.armed_ms.load(Ordering::Relaxed) == 0 {
            self.deadline.set(now + self.budget);
            self.armed_ms.store(now_ms(), Ordering::Relaxed);
        }
    }

    /// The instant the run must be finished by.
    pub fn deadline(&self) -> Instant {
        self.deadline.get()
    }

    /// Whether the deadline has passed on the clock now.
    pub fn past(&self) -> bool {
        self.past_at(Instant::now())
    }

    /// Whether the deadline has passed at `now` - the test's half of [`Self::past`].
    pub fn past_at(&self, now: Instant) -> bool {
        now >= self.deadline.get()
    }
}

/// Who runs a gate - 's seam, and the fleet is now one of its two implementations.
pub trait GateRunner: Send + Sync {
    /// Run `steps` in `worktree`, in order, stopping at the first red one.
    fn run(&self, worktree: &Path, steps: &[String], ctl: &GateControl) -> GateRun;
    /// The same run, told what it is compared against ([`GateSubject`]) - so every step hears
    /// `LETIBOT_GATE_BASE` and can read the changed-path list. A runner that cannot carry the two
    /// to its steps (a test's own, a VM whose environment does not reach) keeps `run`'s behaviour.
    fn run_for(
        &self,
        worktree: &Path,
        steps: &[String],
        ctl: &GateControl,
        _subject: &GateSubject,
    ) -> GateRun {
        self.run(worktree, steps, ctl)
    }
    /// What this runner is, for the row: `local`, or the host's name.
    fn name(&self) -> String {
        "local".to_string()
    }
    /// This runner's form for `[queue] gate_in = "firecode"`, or `None` when it has none.
    fn firecode(&self) -> Option<Arc<dyn GateRunner>> {
        None
    }
    /// The disk this runner's gate is under - `[queue] gate_cache_days` and `gate_min_free`, read
    /// with the runner's own answer because the two are one question: *where does this gate build,
    /// and how much room must be there*. A fixture's runner answers [`Policy::default`], which is
    /// no floor at all, so a test never depends on how full the box it runs on is.
    fn gate_policy(&self) -> super::gate_cache::Policy {
        super::gate_cache::Policy::default()
    }
}

/// The daemon's gate: here, or on a declared host when `[queue] gate_host` / `--gate-host` names one.
#[derive(Debug, Default, Clone)]
pub struct LocalGate;

impl GateRunner for LocalGate {
    /// Host and cap are read when the gate starts, not at daemon start, so an edited cap applies to the next gate.
    /// [`run_with_memory`] resolves the cap once, so one gate never judges two steps by different numbers.
    fn run(&self, worktree: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        run_gate(gate_host().as_deref(), worktree, steps, ctl, gate_memory())
    }

    fn run_for(
        &self,
        worktree: &Path,
        steps: &[String],
        ctl: &GateControl,
        subject: &GateSubject,
    ) -> GateRun {
        run_gate_for(
            gate_host().as_deref(),
            worktree,
            steps,
            ctl,
            gate_memory(),
            subject,
        )
    }

    /// The name the row carries: the host's, or `local`.
    fn name(&self) -> String {
        gate_host().unwrap_or_else(|| "local".to_string())
    }

    fn firecode(&self) -> Option<Arc<dyn GateRunner>> {
        Some(Arc::new(super::gate_firecode::FirecodeGate {
            host: gate_host(),
            ready: Arc::new(super::gate_firecode::Doctor),
            memory: gate_memory(),
        }))
    }

    fn gate_policy(&self) -> super::gate_cache::Policy {
        super::gate_cache::policy()
    }
}

/// The gate on one declared host - `hosts.toml`'s machine, reached over its own key and
/// root (`mergequeue::gate_host`).
#[derive(Debug, Clone)]
pub struct HostGate {
    pub host: String,
}

impl GateRunner for HostGate {
    fn run(&self, worktree: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        super::gate_host::run_on_host(&self.host, worktree, steps, ctl, false)
    }

    fn run_for(
        &self,
        worktree: &Path,
        steps: &[String],
        ctl: &GateControl,
        subject: &GateSubject,
    ) -> GateRun {
        super::gate_host::run_on_host_for(&self.host, worktree, steps, ctl, false, subject)
    }

    fn name(&self) -> String {
        self.host.clone()
    }

    fn gate_policy(&self) -> super::gate_cache::Policy {
        super::gate_cache::policy()
    }
}

/// [`LocalGate`]'s run, under a memory cap named by the caller - `[memory] gate` in the daemon, a
/// small one in the test that proves a step is killed at it alone.
pub fn run_with_memory(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
) -> GateRun {
    run_with_subject(worktree, steps, ctl, memory, &GateSubject::default())
}

/// [`run_with_memory`] for a run that knows what it is compared against ([`GateSubject`]): the same
/// run, with `LETIBOT_GATE_BASE` and the changed-path list in every step's environment.
pub fn run_with_subject(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    subject: &GateSubject,
) -> GateRun {
    run_with_tick_subject(worktree, steps, ctl, memory, &Tick::default(), subject)
}

/// [`run_with_memory`] on a tick of the caller's choosing. The daemon pokes each step every
/// `tick.every` and a step that is not poked for `tick.miss` of them ends itself, so a test can
/// prove that with a tenth of a second rather than the real twenty.
pub fn run_with_tick(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    tick: &Tick,
) -> GateRun {
    run_with_tick_subject(worktree, steps, ctl, memory, tick, &GateSubject::default())
}

/// [`run_with_tick`] for a run that carries a subject.
pub fn run_with_tick_subject(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    tick: &Tick,
    subject: &GateSubject,
) -> GateRun {
    run_steps(
        worktree,
        steps,
        ctl,
        memory,
        How {
            launch: &|s| s.to_string(),
            isolate: true,
            tick: *tick,
            subject,
            max_jobs: None,
        },
    )
}

/// [`run_with_subject`] for the queue itself: the build's jobs are bounded by
/// [`GATE_DEFAULT_JOBS`], so a memory cap that pays for more never raises it above the default.
fn run_with_default_jobs(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    subject: &GateSubject,
) -> GateRun {
    run_steps(
        worktree,
        steps,
        ctl,
        memory,
        How {
            launch: &|s| s.to_string(),
            isolate: true,
            tick: Tick::default(),
            subject,
            max_jobs: Some(GATE_DEFAULT_JOBS),
        },
    )
}

/// [`run_with_memory`] where `launch` turns a step into the command line the shell runs: the row,
/// the deadline and the verdict stay the step's. How `[queue] gate_in = "firecode"` puts a VM
/// between the step and the host.
pub fn run_with_launcher(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    launch: &dyn Fn(&str) -> String,
) -> GateRun {
    run_with_launcher_subject(
        worktree,
        steps,
        ctl,
        memory,
        launch,
        &GateSubject::default(),
    )
}

/// [`run_with_launcher`] for a run that carries a subject. The launcher is the boundary, so the two
/// facts reach the step through `launch` itself ([`GateSubject::prelude`]) and this only hands it on.
pub fn run_with_launcher_subject(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    launch: &dyn Fn(&str) -> String,
    subject: &GateSubject,
) -> GateRun {
    // The launcher starts a VM, which needs the daemon's HOME; the VM is the step's boundary.
    run_steps(
        worktree,
        steps,
        ctl,
        memory,
        How {
            launch,
            isolate: false,
            tick: Tick::default(),
            subject,
            max_jobs: Some(GATE_DEFAULT_JOBS),
        },
    )
}

/// How a run is carried out, gathered into one value because they are one decision: how a step becomes
/// a command line, whether it runs under the gate's own environment script, the tick it is poked on,
/// and what it is told it is compared against.
struct How<'a> {
    launch: &'a dyn Fn(&str) -> String,
    isolate: bool,
    tick: Tick,
    subject: &'a GateSubject,
    /// The queue's ceiling on `CARGO_BUILD_JOBS`, and the default when the gate is uncapped;
    /// `None` for a low-level caller whose cap decides the whole number.
    max_jobs: Option<usize>,
}

fn run_steps(
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    how: How<'_>,
) -> GateRun {
    let How {
        launch,
        isolate,
        tick,
        subject,
        max_jobs,
    } = how;
    // The cap is resolved once and used twice: the cgroup the step joins is capped with it and the
    // build's parallelism is bounded by it ([`StepEnv`]), so a step is never judged by two numbers.
    let cap = intended_cap(memory);
    let place = placement(memory, cap);
    // One scratch for the whole run, and the gate owns it: made here, handed to every step
    // ([`StepEnv`]), and removed however this function returns - which is why it is a `Drop`
    // ([`GateScratch`]) and not a call at the end of the loop below.
    let scratch = match GateScratch::for_run(worktree) {
        Ok(s) => s,
        Err(why) => return could_not_run(steps, why),
    };
    let mut done: Vec<Done> = Vec::with_capacity(steps.len());
    // What every step of this run shares, gathered once: the tree, the scratch the steps inherit,
    // the cap, and the control the wait loop reads.
    let bound = Bound {
        worktree,
        scratch: scratch.path(),
        cap,
        ctl,
        place: &place,
        isolate,
        tick,
        subject,
        max_jobs,
    };
    // Asked once, as a gate host is, so a machine that cannot meet the demand says so before the
    // suite runs and not after it.
    let apparatus = local_apparatus_with_env(steps, &ctl.gate_env);
    for (i, step) in steps.iter().enumerate() {
        if super::gate_host::plan_step(step, &apparatus).blocked {
            done.push(Done {
                command: step.clone(),
                started_ms: now_ms(),
                elapsed_ms: 0,
                judged: Judged {
                    outcome: MergeGateOutcome::NotRun,
                    output: String::new(),
                    verdict: Some(GateVerdict::Infra(apparatus_absent_words(
                        step,
                        &apparatus.missing.join("\n"),
                        None,
                    ))),
                },
            });
            break;
        }
        let started = now_ms();
        let refusals = scratch.path().join(format!("refused-{}", i + 1));
        let _ = std::fs::remove_file(&refusals);
        let (end, mem, leftover, io_note) = run_step(
            &bound,
            step,
            &(launch)(step),
            (i + 1, steps.len()),
            &refusals,
        );
        let elapsed = now_ms().saturating_sub(started);
        let refused = std::fs::read_to_string(&refusals).unwrap_or_default();
        let mut judged = judge(step, end, mem, leftover, ctl.budget, &refused);
        if let Some(note) = io_note {
            let room = EVIDENCE_BYTES.saturating_sub(note.len() + 1);
            if judged.output.len() > room {
                let mut at = room;
                while at > 0 && !judged.output.is_char_boundary(at) {
                    at -= 1;
                }
                judged.output.truncate(at);
            }
            if judged.output.is_empty() {
                judged.output = note;
            } else {
                judged.output.push('\n');
                judged.output.push_str(&note);
            }
        }
        let last = judged.verdict.is_some();
        done.push(Done {
            command: step.clone(),
            started_ms: started,
            elapsed_ms: elapsed,
            judged,
        });
        if last {
            break;
        }
    }
    assemble(steps, done)
}

/// The one place a step's end becomes a row and a verdict - shared by both machines, so a host gate
/// cannot read a red step differently from a local one.
pub(crate) fn judge(
    step: &str,
    outcome: StepEnd,
    mem: StepMemory,
    leftover: usize,
    budget: Duration,
    refused: &str,
) -> Judged {
    let exit = match &outcome {
        StepEnd::Red(_, e) => Some(*e),
        _ => None,
    };
    let evidence = mem.evidence(leftover, exit);
    // The note is inside the row's cap too - [`read_excerpt`] leaves [`NOTE_BYTES`] for it, and this
    // is what makes that a budget rather than an expectation.
    let note = evidence.map(|line| cut_to(&line, NOTE_BYTES, " …"));
    let with_memory = |out: String| match &note {
        Some(line) if out.is_empty() => line.clone(),
        Some(line) => format!("{out}\n{line}"),
        None => out,
    };
    let (word, output, verdict) = match outcome {
        StepEnd::Red(out, exit) => {
            // A step that did not pass is read once more before it is called red: killed at the cap
            // or near it with no failing code, is the gate's limit, and killed by a signal before any
            // code failed is somebody else's hand. Neither judged the branch.
            let cause = red_cause(&out, exit, &mem, refused);
            let clause = match &mem {
                StepMemory::Used(u) => u.clause(),
                StepMemory::Uncapped(_) => "uncapped".to_string(),
                StepMemory::Elsewhere(host) => format!("on `{host}`"),
                StepMemory::Unknown => "its memory could not be read".to_string(),
            };
            // A host gate's step is not in a cgroup this daemon made, so the sentence must not claim
            // a count it never took. Same words everywhere else.
            let not_the_cap = match &mem {
                StepMemory::Elsewhere(_) => {
                    format!("{clause}; the gate's memory cap is not in force on that machine")
                }
                _ => format!("{clause}; no OOM kill in its cgroup, so not by the gate's cap"),
            };
            let output = with_memory(out);
            match cause {
                RedCause::Code => (
                    MergeGateOutcome::Failed,
                    output.clone(),
                    Some(GateVerdict::Failed(format!("`{step}` failed:\n{output}"))),
                ),
                RedCause::KilledAtCap(how) => (
                    MergeGateOutcome::Killed,
                    output,
                    Some(GateVerdict::Infra(killed_at_cap_words(
                        step, &clause, &how, leftover,
                    ))),
                ),
                RedCause::KilledBySignal(sig) => (
                    MergeGateOutcome::Killed,
                    output,
                    Some(GateVerdict::Infra(format!(
                        "{GATE_KILLED}: `{step}` was {} before any code failed ({not_the_cap}). It \
                         judged nothing about the code — the tip is UNJUDGED, not red. Gate it \
                         again once whatever killed it is gone",
                        StepExit::Signal(sig).clause()
                    ))),
                ),
                // The machine, not the branch: the step refused to skip, so nothing it would have
                // judged was judged. The row is `not_run` - neither green nor red.
                RedCause::ApparatusAbsent(what) => (
                    MergeGateOutcome::NotRun,
                    output,
                    Some(GateVerdict::Infra(apparatus_absent_words(
                        step,
                        &what,
                        match &mem {
                            StepMemory::Elsewhere(host) => Some(host.as_str()),
                            _ => None,
                        },
                    ))),
                ),
            }
        }
        StepEnd::Ok(out) => (MergeGateOutcome::Passed, with_memory(out), None),
        // The step's own bound, named: this is the gate's deadline and not any poll's, because a
        // reader has to be able to tell a slow build from a slow machine.
        StepEnd::Deadline(out) => (
            MergeGateOutcome::TimedOut,
            with_memory(out),
            Some(GateVerdict::TimedOut(format!(
                "`{step}` was still running when the gate's own deadline passed ({}) and was killed \
                 with its whole process group",
                clause_of(budget)
            ))),
        ),
        StepEnd::Stopped(out, why) => (
            MergeGateOutcome::Killed,
            with_memory(out),
            Some(GateVerdict::Stopped(format!("`{step}` was killed: {why}"))),
        ),
        StepEnd::Infra(why) => (
            MergeGateOutcome::NotRun,
            why.clone(),
            Some(GateVerdict::Infra(format!("`{step}` could not run: {why}"))),
        ),
    };
    Judged {
        outcome: word,
        output,
        verdict,
    }
}

/// A run that could not start at all - a scratch directory the gate cannot make. Every step's row is
/// `NotRun` and the verdict is `Infra`: never `failed`, which would say the branch is red when nothing
/// about it was judged.
pub(crate) fn could_not_run(steps: &[String], why: String) -> GateRun {
    let mut rows: Vec<MergeGateStep> = steps
        .iter()
        .map(|s| MergeGateStep {
            command: s.clone(),
            outcome: MergeGateOutcome::NotRun,
            output: String::new(),
            started_ms: 0,
            elapsed_ms: 0,
        })
        .collect();
    if let Some(first) = rows.first_mut() {
        first.output = why.clone();
    }
    GateRun {
        steps: rows,
        verdict: GateVerdict::Infra(format!("the gate could not run: {why}")),
    }
}

/// A duration as a sentence says it - `30 min`, `90 s`, `1500 ms`.
pub(crate) fn clause_of(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0 => format!("{} ms", d.as_millis()),
        s if s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// This machine's answer to [`super::gate_host::apparatus_probe`], only when a step demands
/// apparatus. A probe that cannot answer blocks nothing.
fn local_apparatus_with_env(
    steps: &[String],
    gate_env: &BTreeMap<String, String>,
) -> super::gate_host::Apparatus {
    if !steps
        .iter()
        .any(|s| super::gate_host::apparatus_prefix(s).is_some())
    {
        return Default::default();
    }
    match Command::new("sh")
        .args(["-c", &super::gate_host::apparatus_probe_for(gate_env)])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(out) => super::gate_host::apparatus_from(&String::from_utf8_lossy(&out.stdout)),
        Err(_) => Default::default(),
    }
}

#[cfg(test)]
fn local_apparatus(steps: &[String]) -> super::gate_host::Apparatus {
    local_apparatus_with_env(steps, &BTreeMap::new())
}

/// One step, decided: the row's two words and the verdict it forces, if any.
pub(crate) struct Judged {
    pub outcome: MergeGateOutcome,
    pub output: String,
    pub verdict: Option<GateVerdict>,
}

/// One step that RAN, with when it did and what came of it.
pub(crate) struct Done {
    pub command: String,
    pub started_ms: u64,
    pub elapsed_ms: u64,
    pub judged: Judged,
}

/// The rows and the verdict, from the steps that ran - `done` is a prefix of `steps`, and the step
/// that ended the run is the last of it. Every step after that one is `not_run` with no output
/// because a step the gate never reached is not a step that was green.
pub(crate) fn assemble(steps: &[String], done: Vec<Done>) -> GateRun {
    let mut rows: Vec<MergeGateStep> = Vec::with_capacity(steps.len());
    let mut verdict = GateVerdict::Passed;
    let mut stopped: Option<usize> = None;
    for d in done {
        rows.push(MergeGateStep {
            command: d.command,
            outcome: d.judged.outcome,
            output: d.judged.output,
            started_ms: d.started_ms,
            elapsed_ms: d.elapsed_ms,
        });
        if let Some(v) = d.judged.verdict {
            verdict = v;
            stopped = Some(rows.len());
            break;
        }
    }
    if let Some(n) = stopped {
        rows.extend(steps[n..].iter().map(|s| MergeGateStep {
            command: s.clone(),
            outcome: MergeGateOutcome::NotRun,
            output: String::new(),
            started_ms: 0,
            elapsed_ms: 0,
        }));
    }
    GateRun {
        steps: rows,
        verdict,
    }
}

/// The gate, on the machine the daemon was told to use - `host` `None` is this machine.
pub fn run_gate(
    host: Option<&str>,
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
) -> GateRun {
    run_gate_for(host, worktree, steps, ctl, memory, &GateSubject::default())
}

/// [`run_gate`] for a run that carries what it is compared against.
pub fn run_gate_for(
    host: Option<&str>,
    worktree: &Path,
    steps: &[String],
    ctl: &GateControl,
    memory: Ask,
    subject: &GateSubject,
) -> GateRun {
    match host {
        Some(name) => super::gate_host::run_on_host_for(name, worktree, steps, ctl, false, subject),
        None => run_with_default_jobs(worktree, steps, ctl, memory, subject),
    }
}

/// A gate that never started: every step `not_run`, and the one sentence that says why. The row is
/// `Infra`'s, not `Failed`'s - nothing about the branch was judged.
pub(crate) fn not_run(steps: &[String], why: String) -> GateRun {
    GateRun {
        steps: steps
            .iter()
            .map(|s| MergeGateStep {
                command: s.clone(),
                outcome: MergeGateOutcome::NotRun,
                output: String::new(),
                started_ms: 0,
                elapsed_ms: 0,
            })
            .collect(),
        verdict: GateVerdict::Infra(why),
    }
}

/// How one step ended, as the two machines report it.
pub(crate) enum StepEnd {
    Ok(String),
    Red(String, StepExit),
    Deadline(String),
    Stopped(String, String),
    Infra(String),
}

/// What every step of one gate run shares: the tree it runs in, the scratch its env points at, the
/// cap the run resolved, and the control the wait loop reads.
#[derive(Clone, Copy)]
struct Bound<'a> {
    worktree: &'a Path,
    scratch: &'a Path,
    cap: Option<u64>,
    ctl: &'a GateControl<'a>,
    place: &'a Placement,
    /// Run each step under [`GATE_ENV_SCRIPT`]. Off only for a launcher that is its own boundary.
    isolate: bool,
    /// How often each step is poked, and how long it may go unpoked before its own watchdog ends
    /// it - see [`gate_tick`].
    tick: Tick,
    /// What the run is compared against, in every step's environment.
    subject: &'a GateSubject,
    /// The queue's ceiling on the step's build jobs; `None` leaves the cap's number alone.
    max_jobs: Option<usize>,
}

/// `scripts/gate-env.sh`, the clean step environment `scripts/gate-at.sh` also uses: compiled in,
/// so the queue's steps get the same HOME, XDG dirs and doors as the lead's gate.
const GATE_ENV_SCRIPT: &str = include_str!("../../../../scripts/gate-env.sh");

/// Where [`GATE_ENV_SCRIPT`] puts a run's HOME and XDG dirs, under the run's scratch.
const GATE_ENV_DIR: &str = "env";

/// One step: its end, what its memory did, and how many processes it left behind in its cgroup
/// (killed with it). `at` is which step this is, 1-based, and `of` how many the gate has - the
/// `2 of 4` a pane reads beside the tail.
fn run_step(
    bound: &Bound<'_>,
    step: &str,
    command: &str,
    at: (usize, usize),
    refusals: &Path,
) -> (StepEnd, StepMemory, usize, Option<String>) {
    use std::os::unix::process::CommandExt;
    let Bound {
        worktree,
        scratch,
        cap,
        ctl,
        place,
        isolate,
        tick,
        subject,
        max_jobs,
    } = *bound;
    let env = StepEnv::for_run(worktree, scratch, cap, subject, max_jobs);
    let log = match tempfile_in(worktree) {
        Ok(l) => l,
        Err(e) => return (StepEnd::Infra(e), StepMemory::Unknown, 0, None),
    };
    let (out, err) = match (
        std::fs::File::create(&log),
        std::fs::OpenOptions::new().append(true).open(&log),
    ) {
        (Ok(o), Ok(e)) => (o, e),
        (Err(e), _) | (_, Err(e)) => {
            return (
                StepEnd::Infra(format!("{}: {e}", log.display())),
                StepMemory::Unknown,
                0,
                None,
            );
        }
    };
    // The step a pane can see from here on is published at its spawn, with its pid - the setup
    // below (the scope, the io budget, the spawn) is the gate's own work and not a step's.
    let _running = step_guard(worktree);
    // The step's own cgroup, or the daemon's as before and why. A scope that cannot be made is not a
    // reason to refuse the gate - the gate ran uncapped for its whole life before - so it runs as
    // before and the row says so.
    let (scope, unscoped) = match place {
        Placement::Scoped(cap) => match SiblingScope::open("gate", *cap) {
            Ok(s) => (Some(s), None),
            Err(why) => (None, Some(why)),
        },
        Placement::Unscoped(why) => (None, Some(why.clone())),
    };
    // A low io weight and a hard io.max on the disk the tree and scratch are on; when the cgroup
    // does not have the controller, the row says plainly that no io budget was put on the step.
    let io_note = match &scope {
        Some(s) => configure_gate_io(s, worktree, scratch)
            .err()
            .map(|why| format!("[gate io: no io budget - {why}]")),
        None => {
            let why = match letibot_tools::exec::diskio::io_delegation() {
                Err(why) => why,
                Ok(()) => unscoped
                    .clone()
                    .unwrap_or_else(|| "this step has no cgroup of its own".into()),
            };
            Some(format!("[gate io: no io budget - {why}]"))
        }
    };
    // The host-owned evidence that the join happened (`join_script`'s `$2`): a file the step's
    // own output cannot write.
    let joined = log.with_extension("joined");
    // Where this daemon's pokes land. Primed before the spawn, so a harnessd that dies between the
    // spawn and its first poke leaves a step that knows it: its watchdog owes four ticks, not a
    // file that was never there.
    let beat = gate_tick::beat_beside(&log);
    let _ = std::fs::write(&beat, b"0\n");
    let command = gate_tick::watched(command, &beat, &tick);
    let mut inner: Vec<std::ffi::OsString> = Vec::new();
    if isolate {
        inner.extend(["sh", "-c", GATE_ENV_SCRIPT, "letibot-gate-env"].map(Into::into));
        inner.push(scratch.join(GATE_ENV_DIR).into());
        for (name, value) in &ctl.gate_env {
            inner.push(format!("{name}={value}").into());
        }
    }
    inner.extend(["sh", "-c", command.as_str()].map(Into::into));
    let mut cmd = Command::new("sh");
    match &scope {
        Some(s) => cmd
            .arg("-c")
            .arg(join_script())
            .arg("letibot-gate")
            .arg(s.procs_path())
            .arg(&joined)
            .args(&inner),
        None => cmd.args(&inner[1..]),
    };
    env.apply(&mut cmd);
    if !isolate {
        for (name, value) in &ctl.gate_env {
            cmd.env(name, value);
        }
    }
    cmd.env(letibot_tokencore::apparatus::REFUSALS_ENV, refusals);
    no_core_dumps(&mut cmd);
    lower_priority(&mut cmd);
    // A deliberate `oom_score_adj`, in both arms: a step in a capped scope that inherited `-1000`
    // cannot be killed at that cap, so the cap turns into an OOM loop that writes the box's kernel
    // log until its disk is full. A step left in the daemon's own cgroup gets the same
    // number: the work dies before the daemon, whatever the scope did.
    raise_oom_score(&mut cmd);
    let child = cmd
        .current_dir(worktree)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            let _ = std::fs::remove_file(&log);
            return (
                StepEnd::Infra(format!("sh -c {step:?}: {e}")),
                StepMemory::Unknown,
                0,
                io_note,
            );
        }
    };
    let pgid = child.id() as i32;
    // R748: the command is running NOW, and both clocks of the run start here: arming the control
    // is also what the worker measures the same budget from. Everything before this line - the
    // scratch, the cgroup, the io budget, the spawn - is the gate's setup, and the setup has its
    // own bound ([`GATE_SETUP_DEADLINE`]) so that a loaded box's slow scope cannot time a step out
    // before its first line.
    if at.0 == 1 {
        ctl.arm_at_step();
    }
    watch_step(worktree, step, at.0, at.1, &log);
    watch_pid(worktree, pgid as u32);
    let kill = |child: &mut std::process::Child| kill_group(pgid, child, scope.as_ref());
    // The first poke lands with the spawn, so the window the watchdog counts starts now and not a
    // tick from now. A step whose owner is killed here is ended by the watchdog a window later.
    let _ = gate_tick::poke(&beat);
    let mut last_beat = Instant::now();
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = read_excerpt(&log);
                break if scope.is_some() && !joined.exists() {
                    // The wrapper could not put itself in the cgroup, so the step never ran.
                    StepEnd::Infra(format!(
                        "`{step}` could not join its gate cgroup and was NOT run:\n{text}"
                    ))
                } else if status.success() {
                    StepEnd::Ok(text)
                } else {
                    StepEnd::Red(text, StepExit::of(status))
                };
            }
            Ok(None) => {}
            Err(e) => {
                kill(&mut child);
                break StepEnd::Infra(format!("waiting on `{step}`: {e}"));
            }
        }
        if ctl.past() {
            kill(&mut child);
            break StepEnd::Deadline(read_excerpt(&log));
        }
        if ctl.stop.load(Ordering::Relaxed) {
            kill(&mut child);
            break StepEnd::Stopped(read_excerpt(&log), "the daemon is stopping".into());
        }
        if last_beat.elapsed() >= tick.every {
            last_beat = Instant::now();
            // The poke is what tells the step's watchdog this daemon is here, and the same round
            // asks the lease: the 100 ms sleep below waits on a child and is nobody's round trip.
            let _ = gate_tick::poke(&beat);
            if !(ctl.alive)() {
                kill(&mut child);
                break StepEnd::Stopped(
                    read_excerpt(&log),
                    "this daemon lost the repository's lease, so it may not land".into(),
                );
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(&joined);
    let _ = std::fs::remove_file(&beat);
    // Read BEFORE the close, which removes the files the kernel counts in.
    let (memory, leftover) = match scope {
        Some(s) => (
            s.memory_use()
                .map(StepMemory::Used)
                .unwrap_or(StepMemory::Unknown),
            s.close(),
        ),
        None => (StepMemory::Uncapped(unscoped.unwrap_or_default()), 0),
    };
    (end, memory, leftover, io_note)
}

/// Give the step's cgroup a low relative io weight and a hard io.max write budget on every block
/// device the tree and its scratch write to, or say why no io budget could be put on it.
fn configure_gate_io(scope: &SiblingScope, worktree: &Path, scratch: &Path) -> Result<(), String> {
    letibot_tools::exec::diskio::io_delegation()?;
    let at = scope.path().join("io.weight");
    if at.exists() {
        std::fs::write(&at, GATE_IO_WEIGHT)
            .map_err(|e| format!("writing `{}` failed: {e}", at.display()))?;
    }
    use letibot_tools::exec::diskio::Disks as _;
    let mut devices: Vec<String> = Vec::new();
    for p in [
        worktree,
        scratch,
        Path::new("/var/tmp"),
        std::env::temp_dir().as_path(),
    ] {
        for d in letibot_tools::exec::diskio::HostDisks.devices(p) {
            if !devices.contains(&d) {
                devices.push(d);
            }
        }
    }
    let res = letibot_tools::exec::diskio::write_io_max(
        scope.path(),
        &devices,
        Some(GATE_IO_MAX_WBPS),
        Some(GATE_IO_MAX_WIOPS),
    );
    res.map_err(|e| format!("io.max on the gate's disk: {e}"))
}

/// Put the step and everything it forks at nice 19: a gate runs below the box's own work.
fn lower_priority(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setpriority` between fork and exec touches only this child's priority.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpriority(libc::PRIO_PROCESS, 0, 19) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Every process a step starts inherits a core limit of zero. A gate step killed for writing a
/// file too big is the gate's own doing, and a core dump from one wakes a crash reporter that has
/// nothing to report - on one box 121k of them filled a user manager's unit table.
fn no_core_dumps(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `setrlimit` is called between fork and exec, touches only this child's limits and
    // allocates nothing; a failure is reported as the spawn's error rather than ignored.
    unsafe {
        cmd.pre_exec(|| {
            let mut lim = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_CORE, &mut lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            lim.rlim_cur = 0;
            if libc::setrlimit(libc::RLIMIT_CORE, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Kill another process's step group: `SIGTERM`, up to two seconds, then `SIGKILL`. Falls back to
/// the leader's own pid when it was never its own group leader.
pub fn kill_process_group(pid: u32) {
    if pid == 0 || pid == std::process::id() {
        return;
    }
    let pgid = pid as i32;
    // SAFETY: `killpg` with a pid a gate recorded for its own step; a gone group answers ESRCH.
    let term = unsafe { libc::killpg(pgid, libc::SIGTERM) };
    if term != 0 {
        unsafe {
            libc::kill(pgid, libc::SIGTERM);
        }
    }
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until && !group_gone(pid) {
        std::thread::sleep(Duration::from_millis(25));
    }
    if group_gone(pid) {
        return;
    }
    let kill = unsafe { libc::killpg(pgid, libc::SIGKILL) };
    if kill != 0 {
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
    std::thread::sleep(Duration::from_millis(100));
}

fn group_gone(pid: u32) -> bool {
    let leader = letibot_tools::exec::procs::read(pid);
    if leader.is_some_and(|p| p.state != 'Z') {
        return false;
    }
    // The leader is gone or a zombie; a survivor in its group still answers `killpg 0`.
    (unsafe { libc::killpg(pid as i32, 0) }) != 0
}

/// `SIGTERM` to the whole group, five seconds, then `SIGKILL` - and `cgroup.kill` on the step's
/// own cgroup when it has one, which reaches a grandchild that left the group (`setsid`, a
/// daemonising test server) - and the child reaped.
fn kill_group(pgid: i32, child: &mut std::process::Child, scope: Option<&SiblingScope>) {
    // SAFETY: `killpg` with a pid this process spawned into its own group; a group that is
    // already gone answers ESRCH, which is the outcome wanted.
    unsafe {
        libc::killpg(pgid, libc::SIGTERM);
    }
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: as above. Sent even when the leader exited: a grandchild may still hold the group.
    unsafe {
        libc::killpg(pgid, libc::SIGKILL);
    }
    if let Some(s) = scope {
        let _ = s.kill();
    }
    let _ = child.wait();
}

pub(crate) fn tempfile_in(worktree: &Path) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("letibot-gate");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // The gate's own log, in the box's temp dir and not the step's scratch, so the step cannot write
    // its own evidence. The sequence number keeps two gates starting in one millisecond from sharing
    // one log and reading each other's truncation.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = format!(
        "{}-{}-{}-{}.log",
        std::process::id(),
        now_ms(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        worktree
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    Ok(dir.join(name))
}

/// A step's output as its row keeps it - [`excerpt`] at [`EXCERPT_BYTES`], the room left of
/// [`EVIDENCE_BYTES`] once the note [`judge`] appends has been paid for. Both machines read a step's
/// output through here, so the row's arithmetic is the same on both.
pub(crate) fn read_excerpt(log: &Path) -> String {
    let bytes = std::fs::read(log).unwrap_or_default();
    excerpt(&String::from_utf8_lossy(&bytes), EXCERPT_BYTES)
}

/// [`read_excerpt`]'s rule over text this box already has - the output of a step another daemon ran,
/// read back from the machine that ran it.
pub(crate) fn text_excerpt(text: &str) -> String {
    excerpt(text, EXCERPT_BYTES)
}

/// The end of `text`, at most `cap` bytes in all - the line that says what was left out is inside the
/// cap and not added to it, and it names the byte count it actually dropped. `what` names the bytes
/// the reader is missing.
fn end_of(text: &str, cap: usize, what: &str) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    // The marker's own width depends on the number in it, so the room left for the tail is taken from
    // the WIDEST marker this text can produce. A narrower one then leaves a few bytes unused, which
    // is the harmless direction.
    let marker = |dropped: usize| format!("… [{} {what}]\n", many(dropped, "byte", "bytes"));
    let room = cap.saturating_sub(marker(text.len()).len());
    let mut start = text.len().saturating_sub(room);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    let out = format!("{}{}", marker(start), &text[start..]);
    if out.len() <= cap {
        return out;
    }
    // Only a cap too small to hold the marker itself reaches here, and the cap is a cap: what is
    // left is cut at a character boundary rather than returned over it.
    let mut end = cap;
    while end > 0 && !out.is_char_boundary(end) {
        end -= 1;
    }
    out[..end].to_string()
}

/// The end of `text`, at most `cap` bytes, saying how much was dropped from the front.
pub fn tail(text: &str, cap: usize) -> String {
    end_of(text, cap, "dropped from the front")
}

/// The most of a step's evidence the failure section may take, so a tail survives beside it - what
/// follows a failure is still worth reading when the failure was a build error.
const FAILURE_BYTES: usize = 2_400;

/// How many failing targets the section describes in full; the rest are counted.
const FAILING_TARGETS: usize = 4;

/// How many lines of a panic follow its `panicked at` line - the assertion, the io error.
const PANIC_LINES: usize = 2;

/// The width a quoted line is clipped to, so one long assertion cannot fill the section.
const QUOTED_WIDTH: usize = 240;

/// What the failure section says when the cap cannot hold even it - the LAST thing cut, and
/// only when there is nothing else left to cut.
const SECTION_CUT: &str = "\n[gate excerpt: the failure section itself was cut here]";

/// The least tail worth keeping - below this the end is left out and the section says so
/// rather than the reader getting a marker and three lines.
const MIN_TAIL: usize = 320;

/// The words that say the MACHINE refused the step something - a `fork` with no descriptor left, an
/// allocation the box could not make, a disk with no room. A `fork` at the 256-descriptor ceiling
/// reaches the output as `Too many open files`, which is why that sentence is looked for at all.
const EXHAUSTED: [&str; 5] = [
    "Too many open files",
    "os error 24",
    "Cannot allocate memory",
    "No space left on device",
    "Resource temporarily unavailable",
];

/// What one failing target's output said - the first test that failed in it and why.
#[derive(Debug, PartialEq)]
struct FailingTarget {
    /// Cargo's own clause for the target: `-p letibot-harnessd --lib`, or the descriptor libtest
    /// printed when cargo never named it (`unittests src/lib.rs`).
    target: String,
    /// The first test that failed in it.
    test: Option<String>,
    /// The first lines of the panic: its `panicked at` line and what it said.
    panic: Vec<String>,
    /// How many tests failed in it, as far as the output names them.
    failed: usize,
}

/// What a step's WHOLE output says about the code - the counts, cargo's own list of failing targets
/// and the first failure of each. Read from all of the stream because the end of a `cargo test
/// --workspace --no-fail-fast` run is every OTHER target's `running 0 tests` blocks.
#[derive(Debug, Default, PartialEq)]
struct Failures {
    /// Targets libtest started - one `running N tests` line each.
    targets_ran: usize,
    targets_passed: usize,
    targets_failed: usize,
    tests_passed: u64,
    tests_failed: u64,
    /// Cargo's verdict verbatim: `error: N target(s) failed:` and the names under it.
    summary: Vec<String>,
    /// The names under that verdict without their backticks - cargo's own names for the failing
    /// targets, which is what a target's segment is matched against.
    named: Vec<String>,
    /// One per failing target, in the order the targets ran.
    targets: Vec<FailingTarget>,
    /// Lines from anywhere in the stream that say the machine refused the step something.
    exhausted: Vec<String>,
}

/// `s` cut to `width` bytes at a character boundary, saying it was cut.
fn clip(s: &str, width: usize) -> String {
    if s.len() <= width {
        return s.to_string();
    }
    format!("{} …", bytes_head(s, width))
}

/// `s` cut to at most `room` bytes and ending with `marker` - the marker is inside the room, not added
/// to it. When even the marker does not fit the marker gives way: a cap exceeded by the sentence about
/// exceeding it is how a row came out 338 bytes over.
fn cut_to(s: &str, room: usize, marker: &str) -> String {
    let mut end = room.saturating_sub(marker.len()).min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(room);
    out.push_str(&s[..end]);
    out.push_str(marker);
    if out.len() > room {
        let mut at = room;
        while at > 0 && !out.is_char_boundary(at) {
            at -= 1;
        }
        out.truncate(at);
    }
    out
}

/// The number immediately before `what` in `s` - `782` for `… 782 passed; 1 failed; …`.
fn number_before(s: &str, what: &str) -> u64 {
    s.find(what)
        .and_then(|i| s[..i].split(|c: char| !c.is_ascii_digit()).next_back())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Cargo's own verdict on failing test targets: `error: 2 targets failed:`.
fn targets_failed_head(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("error: ") else {
        return false;
    };
    let Some((n, rest)) = rest.split_once(' ') else {
        return false;
    };
    n.parse::<usize>().is_ok() && (rest == "target failed:" || rest == "targets failed:")
}

/// `error: test failed, to rerun pass `-p letibot-harnessd --lib`` → the clause in backticks.
/// Cargo writes it once per failing target, AFTER that target's output, so it is the boundary
/// that says whose failures the lines before it are.
fn rerun_clause(s: &str) -> Option<String> {
    let rest = s.strip_prefix("error: test failed, to rerun pass ")?;
    Some(rest.trim().trim_matches('`').to_string())
}

/// `test worker::a_test... FAILED` → `worker::a_test`.
fn test_failed_name(s: &str) -> Option<String> {
    let rest = s.strip_prefix("test ")?.strip_suffix(" ... FAILED")?;
    Some(rest.to_string())
}

/// `---- worker::a_test stdout ----` → `worker::a_test` (libtest's header for a failing test's
/// own output).
fn block_name(s: &str) -> Option<String> {
    let rest = s.strip_prefix("---- ")?.strip_suffix(" stdout ----")?;
    Some(rest.to_string())
}

/// `running 12 tests` - one per target libtest started, so the count says how much of a run the output
/// is talking about; a workspace run whose every target prints `running 0 tests` is otherwise
/// indistinguishable from a run that did nothing.
fn running_count(s: &str) -> Option<usize> {
    let rest = s.strip_prefix("running ")?;
    let n = rest.split(' ').next()?.parse::<usize>().ok()?;
    rest.contains(" test").then_some(n)
}

/// ` Running unittests src/lib.rs (target/debug/deps/x-1)` → `unittests src/lib.rs`.
fn running_descriptor(s: &str) -> Option<String> {
    let rest = s.strip_prefix("Running ")?;
    Some(match rest.rsplit_once(" (") {
        Some((what, _)) => what.to_string(),
        None => rest.to_string(),
    })
}

/// Where one target's output begins - cargo's own ` Running …` or ` Doc-tests …` line, the
/// only thing in the stream that says where one target's output ends and the next begins.
fn target_start(raw: &str) -> Option<String> {
    if !raw.starts_with(char::is_whitespace) {
        return None;
    }
    let s = raw.trim();
    if s.starts_with("Running ") && s.contains(" (") && s.ends_with(')') {
        return running_descriptor(s);
    }
    let doc = s.strip_prefix("Doc-tests ")?;
    (!doc.is_empty() && !doc.contains(char::is_whitespace)).then(|| s.to_string())
}

/// The clause cargo runs a target again by, derived from the descriptor cargo printed for it -
/// `unittests src/lib.rs` is `--lib`, `tests/httphead.rs` is `--test httphead`. This is what ties a
/// target's segment to its name in cargo's own `error: N target(s) failed:` list.
fn descriptor_clause(descriptor: &str) -> Option<String> {
    if let Some(doc) = descriptor.strip_prefix("Doc-tests ") {
        return (!doc.is_empty()).then(|| "--doc".to_string());
    }
    let path = descriptor.strip_prefix("unittests ").unwrap_or(descriptor);
    if path == "src/lib.rs" {
        return Some("--lib".to_string());
    }
    if let Some(rest) = path.strip_prefix("tests/") {
        let name = rest.strip_suffix(".rs")?;
        let name = name.strip_suffix("/main").unwrap_or(name);
        return (!name.is_empty()).then(|| format!("--test {name}"));
    }
    let bin = path.strip_prefix("src/bin/")?.strip_suffix(".rs")?;
    (!bin.is_empty()).then(|| format!("--bin {bin}"))
}

/// Whether `clause` is cargo's name for a target that `want` would be run as - `-p letibot-harnessd
/// --test httphead` for `--test httphead`, and `--lib` for `--lib`.
fn names_clause(clause: &str, want: &str) -> bool {
    clause == want || clause.ends_with(&format!(" {want}"))
}

/// One target's slice of a step's output, cut at the line cargo printed before running it.
/// `descriptor` is empty for the lines before the first one - the build.
struct Segment<'a> {
    descriptor: String,
    lines: &'a [&'a str],
}

impl<'a> Segment<'a> {
    /// The stream cut into targets, in the order they ran. A stream with no `Running` line at all - an
    /// older cargo, a hand-written step, a runner that is not cargo - comes back as ONE segment, which
    /// is the honest reading: nothing said where a target began, so nothing may claim to know.
    fn all(lines: &'a [&'a str]) -> Vec<Segment<'a>> {
        let mut out: Vec<Segment<'a>> = Vec::new();
        let mut from = 0usize;
        let mut descriptor = String::new();
        for (i, raw) in lines.iter().enumerate() {
            let Some(d) = target_start(raw) else {
                continue;
            };
            if i > from || !descriptor.is_empty() {
                out.push(Segment {
                    descriptor: std::mem::take(&mut descriptor),
                    lines: &lines[from..i],
                });
            }
            from = i;
            descriptor = d;
        }
        if from < lines.len() {
            out.push(Segment {
                descriptor,
                lines: &lines[from..],
            });
        }
        out
    }

    /// The `error: test failed, to rerun pass …` cargo wrote INSIDE this target's own output -
    /// cargo writes it once per failing target, after that target's block and before the next
    /// `Running` line, which is what makes it this target's name and not a neighbour's.
    fn clause(&self) -> Option<String> {
        self.lines.iter().find_map(|raw| rerun_clause(raw.trim()))
    }
}

/// Whether two spellings name one test - libtest adds ` - should panic` to the name it prints in
/// the run and not to the header of the test's own output block, so one test has two names.
fn same_test(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|r| r.starts_with(" - "))
        || b.strip_prefix(a).is_some_and(|r| r.starts_with(" - "))
}

/// `thread 'worker::a_test' (472254183) panicked at crates/…:12:5:` → `worker::a_test`.
/// libtest runs a test on a thread named after it, which is what ties a panic printed in
/// the run to its test. The name ends at the closing quote, not at the end of the head
fn panic_thread(s: &str) -> Option<&str> {
    let at = s.find("panicked at")?;
    let rest = s[..at].trim().strip_prefix("thread '")?;
    rest.split_once('\'').map(|(name, _)| name)
}

/// Every test a segment reported FAILED, in the order it reported them - the `test <name>...
/// FAILED` lines, and the `---- <name> stdout ----` headers (libtest writes one per failed test
/// and for no other kind of test).
fn failed_names(seg: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for raw in seg {
        let s = raw.trim();
        if let Some(name) = test_failed_name(s).or_else(|| block_name(s))
            && !names.iter().any(|n| same_test(n, &name))
        {
            names.push(name);
        }
    }
    names
}

/// What the failed test printed - and only if it failed. libtest writes a failing test's own output
/// under `---- <name> stdout ----`, and with `-- --nocapture` it prints it in the run instead. Both are
/// tied to the test by NAME, because quoting another test's panic is worse than saying nothing.
fn evidence(seg: &[&str], test: &str) -> Vec<String> {
    let mut block: Option<String> = None;
    for (i, raw) in seg.iter().enumerate() {
        let s = raw.trim();
        if let Some(name) = block_name(s) {
            block = Some(name);
            continue;
        }
        if s == "failures:" || s.starts_with("test result: ") {
            block = None;
        }
        if !s.contains("panicked at") {
            continue;
        }
        let in_its_block = block.as_deref().is_some_and(|b| same_test(b, test));
        let its_thread = panic_thread(s).is_some_and(|t| same_test(t, test));
        if !in_its_block && !its_thread {
            continue;
        }
        let mut out = vec![clip(s, QUOTED_WIDTH)];
        // The panic's own message follows it: the assertion, the io error, the sentence.
        let mut j = i + 1;
        while j < seg.len() && out.len() <= PANIC_LINES {
            let said = seg[j].trim();
            if said.is_empty() {
                break;
            }
            out.push(clip(said, QUOTED_WIDTH));
            j += 1;
        }
        return out;
    }
    // No panic this test printed - a `#[should_panic]` that did not panic, a test that failed on a
    // status libtest reported only by name. The NAME is what a person needs.
    vec![clip(&format!("test {test} ... FAILED"), QUOTED_WIDTH)]
}

/// One failing target, read out of its OWN segment of the output - the first test that
/// segment reported FAILED and the panic it printed. `clause` is cargo's name for the
/// target, empty when nothing named it
fn failing_target(seg: &[&str], clause: &str, descriptor: &str) -> Option<FailingTarget> {
    let names = failed_names(seg);
    let cargo_said = !clause.is_empty();
    let libtest_said = !names.is_empty()
        || seg
            .iter()
            .any(|raw| raw.trim().starts_with("test result: FAILED."));
    if !cargo_said && !libtest_said {
        return None;
    }
    let target = if !clause.is_empty() {
        clause.to_string()
    } else if !descriptor.is_empty() {
        descriptor.to_string()
    } else {
        seg.iter()
            .find_map(|l| target_start(l))
            .unwrap_or_else(|| "the step's own output".to_string())
    };
    let Some(test) = names.first().cloned() else {
        // A target that failed and named no test: its binary never started, or it was killed
        // before libtest could report. Saying so is the honest answer.
        return Some(FailingTarget {
            target,
            test: None,
            panic: Vec::new(),
            failed: 0,
        });
    };
    let panic = evidence(seg, &test);
    Some(FailingTarget {
        target,
        test: Some(test),
        panic,
        failed: names.len(),
    })
}

/// Read a step's whole output once, for what it says about the code. The stream is cut into
/// ONE SEGMENT PER TARGET at the line cargo prints before running it, because a cut per
/// `error
fn failures(text: &str) -> Failures {
    let lines: Vec<&str> = text.lines().collect();
    // nextest says it in its own words, and the libtest lines it quotes afterwards belong to ONE
    // test each: read as a target's they would double every count. Its own reading wins.
    if let Some(f) = nextest_failures(&lines) {
        return f;
    }
    let mut f = Failures::default();
    for (i, raw) in lines.iter().enumerate() {
        let s = raw.trim();
        if targets_failed_head(s) {
            f.summary.push(s.to_string());
            // The names under it, indented - `` `-p letibot-harnessd --lib` ``.
            let mut j = i + 1;
            while j < lines.len()
                && !lines[j].trim().is_empty()
                && lines[j].starts_with(char::is_whitespace)
            {
                f.summary.push(lines[j].trim().to_string());
                f.named.push(lines[j].trim().trim_matches('`').to_string());
                j += 1;
            }
            continue;
        }
        if s.starts_with("test result: ") {
            if s.starts_with("test result: ok.") {
                f.targets_passed += 1;
            } else if s.starts_with("test result: FAILED.") {
                f.targets_failed += 1;
            }
            f.tests_passed += number_before(s, " passed;");
            f.tests_failed += number_before(s, " failed;");
        } else if running_count(s).is_some() {
            f.targets_ran += 1;
        }
    }
    // Each target on its own. The name is cargo's: the clause inside the target's own output first
    // then the same target's name in cargo's `error: N target(s) failed:` list - which still names a
    // target whose output cargo never reached.
    for seg in Segment::all(&lines) {
        let clause = seg.clause().or_else(|| {
            let want = descriptor_clause(&seg.descriptor)?;
            f.named.iter().find(|c| names_clause(c, &want)).cloned()
        });
        if let Some(t) = failing_target(seg.lines, clause.as_deref().unwrap_or(""), &seg.descriptor)
        {
            f.targets.push(t);
        }
    }
    f.exhausted = exhausted_lines(text);
    f
}

/// The lines that say the MACHINE refused the step something, from anywhere in its output.
fn exhausted_lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if out.len() < 3 && !out.iter().any(|e| e == l) && EXHAUSTED.iter().any(|w| l.contains(w)) {
            out.push(clip(l, QUOTED_WIDTH));
        }
    }
    out
}

/// `        FAIL [   0.005s] (1/4) letibot-harnessd tests::a_test` → the binary's id and the test's
/// name. nextest prints one of these per failing test, and again under its summary; `(N/M)` is the
/// run's own counter and belongs to neither.
fn nextest_fail(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    let s = match s.strip_prefix("TRY ") {
        // A retry names the attempt before the status: `TRY 1 FAIL [ … ]`.
        Some(rest) => rest.split_once(' ').map(|(_, r)| r).unwrap_or(rest),
        None => s,
    };
    let rest = s.strip_prefix("FAIL [")?;
    let mut id = rest.split_once(']')?.1.trim();
    if let Some((_, after)) = id.strip_prefix('(').and_then(|r| r.split_once(") ")) {
        id = after;
    }
    let (binary, test) = id.split_once(' ')?;
    Some((binary.to_string(), test.trim().to_string()))
}

/// `     Summary [   0.008s] 4 tests run: 2 passed, 2 failed, 0 skipped` → how many tests ran, how
/// many passed, how many failed. One line for the whole step, where libtest writes one
/// `test result:` per test binary.
fn nextest_summary(s: &str) -> Option<(usize, u64, u64)> {
    let rest = s.trim().strip_prefix("Summary [")?;
    let after = rest.split_once(']')?.1.trim();
    let (ran, counts) = after.split_once(" run: ")?;
    let ran: usize = ran.split(' ').next()?.parse().ok()?;
    Some((
        ran,
        number_before(counts, " passed"),
        number_before(counts, " failed"),
    ))
}

/// `    Starting 1985 tests across 1 binary` → how many binaries the run started, which is the
/// count of targets a nextest step has.
fn nextest_start(s: &str) -> Option<usize> {
    let after = s
        .trim()
        .strip_prefix("Starting ")?
        .split_once(" across ")?
        .1;
    after.split(' ').next()?.parse().ok()
}

/// Whether a line begins nextest's per-test status output - the boundary of the captured output
/// that follows a `FAIL` line.
fn nextest_status_line(s: &str) -> bool {
    s.starts_with("FAIL [")
        || s.starts_with("PASS [")
        || s.starts_with("SLOW [")
        || s.starts_with("LEAK [")
        || s.starts_with("TRY ")
        || s.starts_with("Summary [")
        || s.starts_with("Starting ")
        || s.starts_with("────")
}

/// A step's output read the way nextest writes it: one summary line for the whole run, then one
/// `FAIL` line per failing test with that test's captured output under it. `None` when the stream
/// carries no nextest summary, so a `cargo test` log is read exactly as before.
fn nextest_failures(lines: &[&str]) -> Option<Failures> {
    let mut f = Failures::default();
    let mut binaries = 0usize;
    let mut summary = false;
    for raw in lines {
        let s = raw.trim();
        if let Some((_, passed, failed)) = nextest_summary(s) {
            summary = true;
            f.tests_passed = passed;
            f.tests_failed = failed;
        }
        if let Some(n) = nextest_start(s) {
            binaries = binaries.max(n);
        }
    }
    if !summary {
        return None;
    }
    // One entry per failing test, in the order the run reported them: a test that fails while it
    // runs is named again under the summary, and the second naming is the same failure.
    let mut seen: Vec<(String, String)> = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        let Some((binary, test)) = nextest_fail(raw.trim()) else {
            continue;
        };
        if seen
            .iter()
            .any(|(b, t)| b == &binary && same_test(t, &test))
        {
            continue;
        }
        // The test's own output follows its status line, up to the next one.
        let mut block: Vec<&str> = Vec::new();
        for line in &lines[i + 1..] {
            if nextest_status_line(line.trim()) {
                break;
            }
            block.push(line);
        }
        seen.push((binary.clone(), test.clone()));
        let panic = evidence(&block, &test);
        let count = seen.iter().filter(|(b, _)| b == &binary).count();
        match f.targets.iter().position(|t| t.target == binary) {
            Some(at) => f.targets[at].failed = count,
            None => f.targets.push(FailingTarget {
                target: binary,
                test: Some(test),
                panic,
                failed: count,
            }),
        }
    }
    let failing = f.targets.len();
    f.targets_ran = binaries.max(failing);
    f.targets_failed = failing;
    f.targets_passed = f.targets_ran.saturating_sub(failing);
    f.exhausted = exhausted_lines(&lines.join("\n"));
    Some(f)
}

impl Failures {
    /// Whether this output says anything worth leading with - a named failure, or a machine that
    /// refused the step something wherever it said so.
    fn says_something(&self) -> bool {
        !self.targets.is_empty() || !self.summary.is_empty() || !self.exhausted.is_empty()
    }

    /// The one line the excerpt ENDS with, naming what failed - because a reader that keeps only the
    /// end of a row is a real reader (`notices::failing_step` hands the model the last
    /// [`super::notices::TAIL_LINES`] lines of exactly this string, and a head's card does the same).
    fn pointer(&self) -> String {
        if let Some(t) = self.targets.first() {
            return match &t.test {
                Some(name) => format!(
                    "[gate excerpt: what failed is at the TOP of this row: `{name}` in `{}`]",
                    t.target
                ),
                None => format!(
                    "[gate excerpt: what failed is at the TOP of this row: `{}`]",
                    t.target
                ),
            };
        }
        if let Some(first) = self.summary.first() {
            return format!("[gate excerpt: what failed is at the TOP of this row: {first}]");
        }
        "[gate excerpt: the machine refused the step something — see the TOP of this row]".into()
    }

    /// The failure section, at most `budget` bytes: the counts, cargo's list of failing targets, then
    /// each target's first failing test and its panic - and, from anywhere in the stream, the lines
    /// that say a resource ran out.
    fn words(&self, budget: usize) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "[gate excerpt: {} ran — {} passed, {} failed; {} passed, {} failed. What follows is \
             taken from the whole of the step's output, not only its end]\n",
            many(self.targets_ran, "target", "targets"),
            self.targets_passed,
            self.targets_failed,
            many(self.tests_passed as usize, "test", "tests"),
            self.tests_failed
        ));
        if !self.summary.is_empty() {
            out.push_str(&self.summary.join("\n"));
            out.push('\n');
        }
        for t in self.targets.iter().take(FAILING_TARGETS) {
            let mut head = format!("[gate excerpt: failing target `{}`", t.target);
            match &t.test {
                Some(name) => head.push_str(&format!(" — first failing test `{name}`")),
                None => head.push_str(" — it named no failing test"),
            }
            if t.failed > 1 {
                head.push_str(&format!(" ({} tests failed in it)", t.failed));
            }
            head.push_str("]\n");
            out.push_str(&head);
            for line in &t.panic {
                out.push_str(&format!("    {line}\n"));
            }
        }
        if self.targets.len() > FAILING_TARGETS {
            out.push_str(&format!(
                "[gate excerpt: and {} named above]\n",
                many(
                    self.targets.len() - FAILING_TARGETS,
                    "more failing target",
                    "more failing targets"
                )
            ));
        }
        for line in &self.exhausted {
            out.push_str(&format!(
                "[gate excerpt: the step's whole output also says: {line}]\n"
            ));
        }
        let budget = budget.min(FAILURE_BYTES);
        if out.len() > budget {
            out = cut_to(&out, budget, SECTION_CUT);
        }
        out
    }
}

/// What a failed step leaves on its row - the failure first, then as much of the end as the
/// cap allows, because a failing test's name and panic sit hundreds of lines above the last
/// 4 KiB: behind the workspace's other targets printing `running 0 tests`.
pub fn excerpt(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let f = failures(text);
    if !f.says_something() {
        return tail(text, cap);
    }
    let words = f.words(cap);
    let pointer = f.pointer();
    let room = cap.saturating_sub(words.len() + pointer.len() + 2);
    let out = if room < MIN_TAIL {
        // No room for the end. The section and the footer stay, and if the cap cannot hold both the
        // section is what gives way - it is still the last thing to be cut.
        let left_out = format!(
            "[gate excerpt: the end of the step's output is left out — it is {} in all — because \
             what failed is above]",
            many(text.len(), "byte", "bytes")
        );
        let budget = cap.saturating_sub(left_out.len() + pointer.len() + 2);
        format!(
            "{}\n{left_out}\n{pointer}",
            cut_to(&words, budget, SECTION_CUT)
        )
    } else {
        format!(
            "{words}\n{}\n{pointer}",
            end_of(
                text,
                room,
                "of the step's output were left out here; its end follows"
            )
        )
    };
    // Enforced, not aimed at: every budget above is exact, and this makes the cap a fact about the
    // answer rather than about the arithmetic that produced it.
    if out.len() <= cap {
        out
    } else {
        cut_to(&out, cap, "")
    }
}

/// Where a gate's steps build: `<worktree>/target`, absolute - or, when `[queue]
/// gate_cache_root` names a build disk, `<root>/<the tree's own name>` there instead, because the
/// root disk a landing tree sits on is often not the one a 200 GB cache may fill.
pub fn gate_target_dir(worktree: &Path) -> PathBuf {
    if let Some(cache) = super::gate_cache::target_for(worktree) {
        return std::path::absolute(&cache).unwrap_or(cache);
    }
    std::path::absolute(worktree)
        .unwrap_or_else(|_| worktree.to_path_buf())
        .join("target")
}

/// This run's scratch directory, absolute - [`GATE_TMP_ROOT`]`/<the tree's name, at most
/// [`GATE_TMP_NAME_CHARS`]>-<this process's run number>`. The name is per RUN, not per
/// tree
pub fn gate_tmp_dir(worktree: &Path) -> PathBuf {
    gate_tmp_dir_in(Path::new(GATE_TMP_ROOT), worktree)
}

/// [`gate_tmp_dir`] under a scratch root the caller chose: a test's own directory, or a box whose
/// [`GATE_TMP_ROOT`] is not on a disk (the property is the root's, not this string's).
pub fn gate_tmp_dir_in(root: &Path, worktree: &Path) -> PathBuf {
    static RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tree: String = worktree
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .take(GATE_TMP_NAME_CHARS)
        .collect();
    let run = RUN.fetch_add(1, Ordering::Relaxed) + 1;
    root.join(format!("{tree}-{run}"))
}

/// A run's scratch directory, made when the run starts and removed when it ends - on every way out of
/// [`run_with_memory`], the early returns included, which is why it is a `Drop`.
struct GateScratch(PathBuf);

impl GateScratch {
    /// Make this run's scratch, at a name nothing holds. The run number is this process's, so
    /// another daemon or test binary on the box counts the same numbers: a name that exists is
    /// skipped, never cleared, since the run holding it may be alive.
    fn for_run(worktree: &Path) -> Result<GateScratch, String> {
        GateScratch::for_run_in(Path::new(GATE_TMP_ROOT), worktree)
    }

    /// The same under a root the caller chose. See [`gate_tmp_dir_in`].
    fn for_run_in(root: &Path, worktree: &Path) -> Result<GateScratch, String> {
        use std::os::unix::fs::DirBuilderExt;
        // `0700`: a step's scratch holds what the step wrote - on this tree that includes a copy of the
        // operator's store - and `/var/tmp` is world-writable. The mode is set on [`GATE_TMP_ROOT`]
        // as well, when this makes it.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .map_err(|e| format!("{}: {e}", root.display()))?;
        for _ in 0..GATE_TMP_TRIES {
            let dir = gate_tmp_dir_in(root, worktree);
            match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(GateScratch(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Err(format!(
            "{}: {GATE_TMP_TRIES} run names in a row are held by other runs",
            root.display()
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for GateScratch {
    /// Best effort, and said when it is not enough - the voice the rest of the queue uses for what it
    /// could not do. A scratch left behind is disk on the box, and its name is skipped by every
    /// later run.
    fn drop(&mut self) {
        // Tests leave read-only directories behind (a Go module cache), which `remove_dir_all`
        // cannot empty until they are writable again.
        if std::fs::remove_dir_all(&self.0).is_err() {
            let _ = Command::new("chmod")
                .args(["-R", "u+w"])
                .arg(&self.0)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Err(e) = std::fs::remove_dir_all(&self.0)
            && self.0.exists()
        {
            eprintln!(
                "  merge queue: the gate's scratch {} could not be removed: {e}",
                self.0.display()
            );
        }
    }
}

/// The queue's clock, from the tree's one, re-exported because every row this module moves is
/// stamped through `gate::now_ms`.
pub(crate) use letibot_metrics::now_ms;

/// The gate's steps and the install steps split off them ([`INSTALL_MARK`]).
pub type GateAndInstall = (Vec<String>, Vec<String>);

/// A project's gate as the queue reads it: two tiers, each with its install steps split off. Both
/// tiers are non-empty, because [`letibot_tools::gatekeeper::parse_gates`] falls back - so a
/// project with one `Merge gate` section has the same list twice and behaves as it always did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredGate {
    pub quick: GateAndInstall,
    pub full: GateAndInstall,
    /// Whether the project declared `Quick gate`/`Full gate` at all. `false` is one tier: the
    /// landing's gate is the target's, as it was before there were two.
    pub two_tiers: bool,
}

impl DeclaredGate {
    /// One tier's steps and install steps.
    pub fn tier(&self, tier: Tier) -> &GateAndInstall {
        match tier {
            Tier::Quick => &self.quick,
            Tier::Full => &self.full,
        }
    }

    /// One tier's steps, the install ones excluded.
    pub fn steps(&self, tier: Tier) -> &[String] {
        &self.tier(tier).0
    }
}

/// The steps, as the TARGET declares them at `at` - read from that commit's `AGENTS.md` (any case), so
/// a branch cannot change its own gate. `Ok(None)` when the target declares no gate; each tier's
/// second list is its install steps ([`INSTALL_MARK`]), split off to run after the push.
pub fn declared_gate(repo: &Path, at: &str) -> Result<Option<DeclaredGate>, String> {
    let names = git::git(repo, &["ls-tree", "--name-only", at])?;
    let Some(file) = names
        .lines()
        .find(|n| n.eq_ignore_ascii_case("agents.md"))
        .map(str::to_string)
    else {
        return Ok(None);
    };
    let text = git::git(repo, &["show", &format!("{at}:{file}")])?;
    let split = |steps: Vec<String>| -> GateAndInstall {
        steps
            .into_iter()
            .partition(|s: &String| !s.contains(INSTALL_MARK))
    };
    Ok(
        letibot_tools::gatekeeper::parse_gates(&text).map(|g| DeclaredGate {
            quick: split(g.quick),
            full: split(g.full),
            two_tiers: g.two_tiers,
        }),
    )
}

/// The one row a target with no gate records - not an empty list, which reads *nothing ran*.
pub fn no_gate_row(why: &str) -> MergeGateStep {
    MergeGateStep {
        command: String::new(),
        outcome: MergeGateOutcome::NoGate,
        output: why.to_string(),
        started_ms: now_ms(),
        elapsed_ms: 0,
    }
}

/// The green gate - every test's runner that is not about the gate itself.
#[derive(Debug, Default, Clone)]
pub struct GreenGate;

impl GateRunner for GreenGate {
    fn run(&self, _worktree: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
        GateRun {
            steps: steps
                .iter()
                .map(|s| MergeGateStep {
                    command: s.clone(),
                    outcome: MergeGateOutcome::Passed,
                    output: String::new(),
                    started_ms: now_ms(),
                    elapsed_ms: 0,
                })
                .collect(),
            verdict: GateVerdict::Passed,
        }
    }
    fn name(&self) -> String {
        "green (test)".into()
    }
}

#[cfg(test)]
#[cfg(test)]
mod tests;
