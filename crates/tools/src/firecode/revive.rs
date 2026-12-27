//! A session's VM that stopped under it, booted again on the work it left.
//!
//! Every call into a guest asks [`ensure_up`] first. A VM this process brought down itself has left
//! `LIVE` by then, so only one somebody else stopped comes back.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use super::*;

/// How long one call waits on the old run's copy-out. The next call waits again.
const DELIVERY_WAIT: Duration = Duration::from_secs(120);

/// How long a call refused because no VM runs waits for the run's own record to say it ended.
const RECORD_WAIT: Duration = Duration::from_secs(20);

fn held_lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The run a backend's VM is, shared with every holder of that VM, because a revival changes it.
#[derive(Debug, Clone, Default)]
pub(super) struct Run(Arc<Mutex<(String, Vec<u32>)>>);

impl Run {
    pub(super) fn new(id: String) -> Run {
        let pids = if id.is_empty() {
            Vec::new()
        } else {
            held::firecrackers(Path::new("/proc"))
                .into_iter()
                .filter_map(|(run, pid)| (run == id).then_some(pid))
                .collect()
        };
        Run(Arc::new(Mutex::new((id, pids))))
    }

    pub(super) fn id(&self) -> String {
        held_lock(&self.0).0.clone()
    }

    fn becomes(&self, id: String) {
        let next = Run::new(id);
        let next = held_lock(&next.0).clone();
        *held_lock(&self.0) = next;
    }

    /// Whether this run's VM is over: firecode recorded its end, or its firecracker is gone. A run
    /// with neither a record nor a known process is not judged.
    fn ended(&self, bin: &Path) -> bool {
        let (id, pids) = held_lock(&self.0).clone();
        if id.is_empty() {
            return false;
        }
        let recorded = held::runs_dir(bin)
            .map(|r| r.join(&id))
            .is_some_and(|d| d.join("copy_out").exists() || d.join("exit-status").exists());
        recorded
            || (!pids.is_empty()
                && !pids
                    .iter()
                    .any(|p| held::serves(Path::new("/proc"), *p, &id)))
    }
}

/// What the holders of one VM share about its revivals.
#[derive(Debug, Default)]
pub(super) struct Revivals {
    booting: Mutex<()>,
    said: Mutex<Vec<String>>,
}

/// How many of a VM's revivals one session has been told of.
#[derive(Debug, Default)]
pub(super) struct Told(AtomicUsize);

fn live(project: &Path) -> Option<Live> {
    held_lock(&LIVE)
        .iter()
        .find(|vm| vm.project == project)
        .cloned()
}

/// The run of the VM this process holds on `project`, for a session that joins it.
pub(super) fn run_of(project: &Path) -> Option<Run> {
    live(project).map(|vm| vm.run)
}

/// A joiner is told only of what happens after it joined.
pub(super) fn told_so_far(project: &Path) -> Told {
    let n = live(project).map_or(0, |vm| held_lock(&vm.revivals.said).len());
    Told(AtomicUsize::new(n))
}

/// The revivals of `project`'s VM that `told` has not heard of, once.
pub(super) fn untold(project: &Path, told: &Told) -> Option<String> {
    let vm = live(project)?;
    let said = held_lock(&vm.revivals.said);
    let from = told.0.swap(said.len(), Ordering::Relaxed);
    said.get(from..)
        .filter(|s| !s.is_empty())
        .map(|s| s.join("\n"))
}

/// What a run that ended left behind.
enum Left {
    /// The guest's tree, delivered here.
    Tree(PathBuf),
    /// The guest changed nothing, so the copy it was booted on is its work.
    Unchanged,
    /// Still being copied out.
    Coming,
    /// Not delivered, and why.
    Undelivered(String),
}

/// Read a run's copy-out record, waiting while the launcher that writes it is alive.
fn left_by(run_dir: &Path, within: Duration) -> Left {
    let read = |f: &str| {
        std::fs::read_to_string(run_dir.join(f))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    let began = Instant::now();
    loop {
        // The launcher first: a record written as it exits is then never missed.
        let writing = read("launcher")
            .parse()
            .is_ok_and(|pid| held::launches(Path::new("/proc"), pid));
        let record = read("copy_out");
        if let Some(path) = record.strip_prefix("done ") {
            return Left::Tree(PathBuf::from(path.trim()));
        }
        match record.as_str() {
            "none" => return Left::Unchanged,
            "" | "pending" if !writing => {
                return Left::Undelivered("its copy-out never finished".into());
            }
            "" | "pending" if began.elapsed() >= within => return Left::Coming,
            "" | "pending" => std::thread::sleep(Duration::from_millis(250)),
            other => return Left::Undelivered(format!("its copy-out {other}")),
        }
    }
}

/// The sentence for work that is still in the old run's drives. A boot over it would hand the
/// session an older tree as if it were its own.
fn undelivered(run: &str, why: &str) -> String {
    format!(
        "this session's VM (run {run}) stopped and {why}, so no new VM was booted: it would hold \
         an older tree. Calling again gives the same answer. Somebody on the host has to read the \
         work out: `firecode extract {run} --bundle <file>`"
    )
}

/// Make `project` the tree at `from`, deletions included. Repeatable: `from` is only read.
fn carry(from: &Path, project: &Path) -> Result<(), String> {
    if from == project {
        return Ok(());
    }
    let failed = |why: String| format!("carrying {} into the new VM: {why}", from.display());
    std::fs::create_dir_all(project).map_err(|e| failed(e.to_string()))?;
    let out = rsync_cmd(from, project, &[])
        .arg("--delete")
        .output()
        .map_err(|e| failed(e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    Err(failed(
        String::from_utf8_lossy(&out.stderr).trim().to_string(),
    ))
}

/// Settle `project` as `run` left it, and say where that came from.
fn settle(run_dir: &Path, run: &str, project: &Path) -> Result<String, String> {
    match left_by(run_dir, DELIVERY_WAIT) {
        Left::Tree(from) if from.is_dir() => {
            carry(&from, project)?;
            Ok(format!("the tree it left ({})", from.display()))
        }
        Left::Tree(from) => Err(undelivered(
            run,
            &format!("the tree it delivered, {}, is gone", from.display()),
        )),
        Left::Unchanged if project.is_dir() => Ok("its copy, which firecode says it had not \
                                                   changed"
            .into()),
        Left::Unchanged => Err(undelivered(run, "the copy it was booted on is gone")),
        Left::Coming => Err(format!(
            "this session's VM (run {run}) stopped and its work is still being copied out. \
             Nothing was run. The next call waits for it again and boots a new VM on it"
        )),
        Left::Undelivered(why) => Err(undelivered(run, &why)),
    }
}

/// The last run booted on a session's own copy, for a session this process has no VM for: its
/// daemon restarted. `Ok(true)` is a `project` settled as that run left it; `Ok(false)` is no
/// earlier run, or one that left nothing to go on from.
pub(super) fn reopen(bin: &Path, project: &Path) -> Result<bool, String> {
    let Some(runs) = held::runs_dir(bin) else {
        return Ok(false);
    };
    // A run's id starts with its time, so the greatest name is the newest.
    let last = std::fs::read_dir(&runs)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            std::fs::read_to_string(e.path().join("project"))
                .is_ok_and(|p| Path::new(p.trim()) == project)
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .max();
    let Some(id) = last else {
        return Ok(false);
    };
    if !Run::new(id.clone()).ended(bin) {
        return Ok(false);
    }
    match settle(&runs.join(&id), &id, project) {
        Ok(_) => Ok(true),
        // With no copy left there is no older tree to mistake for the work: a fresh copy, as ever.
        Err(_) if !project.exists() => Ok(false),
        Err(why) => Err(why),
    }
}

/// Boot `project`'s VM again if this process holds it and it stopped. `Ok` with nothing done for a
/// VM that is up, or one that is not this process's to boot.
pub(super) fn ensure_up(project: &Path) -> Result<(), String> {
    let Some(vm) = live(project) else {
        return Ok(());
    };
    if !vm.run.ended(&vm.bin) {
        return Ok(());
    }
    // One boot for all the calls that found it gone.
    let _one = held_lock(&vm.revivals.booting);
    if !vm.run.ended(&vm.bin) || live(project).is_none() {
        return Ok(());
    }
    let old = vm.run.id();
    let runs = held::runs_dir(&vm.bin).ok_or("firecode's `runs/` is not where its CLI is")?;
    let left = settle(&runs.join(&old), &old, project)?;
    let new = boot_again(&vm).map_err(|e| {
        format!(
            "this session's VM (run {old}) stopped and a new one did not start: {e}. Nothing was \
             run. Its work is safe, and the next call tries again"
        )
    })?;
    // A close that came during the boot looked for the old run and found nothing to stop.
    if live(project).is_none() {
        down_client(&vm.bin, project);
        return Err("the session was closed while its VM was being booted again".into());
    }
    let said = format!(
        "this session's VM (run {old}) had stopped, so before this call it was booted again as run \
         {new}, on {left}. What was running in it ended, and changes outside the project are gone."
    );
    eprintln!("letibot: {}: {said}", project.display());
    vm.run.becomes(new);
    held_lock(&vm.revivals.said).push(said);
    Ok(())
}

fn boot_again(vm: &Live) -> Result<String, BackendError> {
    let admitted = admit(&vm.spec)?;
    // The project is the session's work now: a boot that fails stops its VM and leaves the tree.
    let mut unwind = Unwind {
        bin: &vm.bin,
        project: &vm.project,
        vm: false,
        armed: true,
        remove: false,
    };
    let (run, _) = boot(
        &vm.spec,
        &vm.bin,
        &vm.project,
        vm.mounted,
        &admitted,
        &mut unwind,
    )?;
    let first = guest_command(&vm.bin, &vm.project, &vm.project, "true", admitted.probe)?;
    if !first.status.success() {
        return Err(BackendError::Io(format!(
            "it came up and takes no command: {}",
            String::from_utf8_lossy(&first.stderr).trim()
        )));
    }
    unwind.armed = false;
    Ok(run)
}

/// Whether a client's stderr is firecode finding no VM: the command never reached a guest.
pub(super) fn found_no_vm(stderr: &[u8]) -> bool {
    let said = String::from_utf8_lossy(stderr);
    said.contains("no VM is running") || said.contains("no VM running for")
}

/// After a call that found no VM, wait for the run's record to agree. `false` when this process
/// does not hold that VM, or the record never came.
pub(super) fn stopped(project: &Path) -> bool {
    let began = Instant::now();
    while let Some(vm) = live(project) {
        if vm.run.ended(&vm.bin) {
            return true;
        }
        if began.elapsed() >= RECORD_WAIT {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}
