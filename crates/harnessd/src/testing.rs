//! The waits a test is allowed to have, and the one process table it may stand in for.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_tools::exec::{
    ExecError, JobId, JobState, JobView, MemoryCap, Monitors, OutputSlice, ProcessHost, Protected,
    Reaping, ScopeId, ScopeKind, SpawnRequest, Waited,
};

/// How long a test may wait for something that should never take this long. A loaded box
/// stretches a wake-up by seconds, so a bound that fails here is a fact about the box.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// Poll `cond` every few milliseconds until it holds or `deadline` passes; report whether it held.
/// This is what a test waits with instead of sleeping a number somebody guessed.
pub(crate) fn wait_until(deadline: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + deadline;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= until {
            return cond();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// One at a time in the whole lib binary: a test that SPAWNS a real process and reads its
/// `/proc/<pid>/stat` stamp cannot share the run with another doing the same. Two of them at once
/// on a loaded box leave a spawned job whose pid is not readable yet, and the reader in the other
/// test says `pid <n> never had a stamp` (`kept_jobs` at eight threads).
///
/// A mutex rather than a `serial` test group because the operator's run is `cargo test`, where
/// nextest's groups do not apply; `.config/nextest.toml` puts the same tests in the group as well,
/// so the gate holds them apart ACROSS processes, which a mutex inside one binary cannot.
pub(crate) fn serial_stamps() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    ONE.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// [`serial_stamps`] with the environment held still for as long: a harness opened here places a
/// job's output file under `$XDG_DATA_HOME` as read at open, and a test moving that meanwhile puts
/// it under a root that test deletes, so the restart keeps nothing. The shared side of the env
/// lock is enough - these tests read it and write nothing - so they overlap the other readers
/// instead of serialising the suite behind a write lock. Locks in one order: stamps, env.
pub(crate) fn serial_stamps_still_env()
-> (std::sync::MutexGuard<'static, ()>, letibot_testenv::EnvRead) {
    (serial_stamps(), letibot_testenv::EnvGuard::read())
}

/// A job as the daemon's listings see it: running, under the child's own scope, with nothing behind
/// it. The rows are what a listing is about; no test needs this job to be a process.
pub(crate) fn a_running_job(id: &str) -> JobView {
    let scope = ScopeId {
        kind: ScopeKind::Session,
        name: format!("job-{id}"),
        path: PathBuf::from(format!("/sys/fs/cgroup/letibot/job-{id}")),
    };
    JobView {
        id: JobId(id.into()),
        command: "cargo test".into(),
        slug: None,
        scope: scope.clone(),
        owner: scope,
        cwd: "/".into(),
        pid: 1,
        background: None,
        state: JobState::Running,
        elapsed: Duration::from_secs(1),
        ran_for: None,
        produced: 0,
        since_last_output: None,
        memory_cap: MemoryCap::NotAsked,
        memory: None,
        output_file: None,
        env_report: None,
        marks: Vec::new(),
        holding: None,
        io: None,
        io_marks: Default::default(),
    }
}

/// A CHILD's job table, as its parent's listing reads it: the rows the test handed, and nothing
/// that runs, kills or scopes. `HarnessTaskRunner::child_hosts` hands one of these up per RUNNING
/// child, and the daemon's listing has to be testable without a second process host - this box
/// cannot start a confined one, and a real child would need a model.
#[derive(Default)]
pub(crate) struct ChildTable {
    jobs: Vec<JobView>,
    watches: Option<Arc<Monitors>>,
}

impl ChildTable {
    /// A child holding exactly these jobs and no watchers.
    pub(crate) fn holding(jobs: Vec<JobView>) -> Arc<Self> {
        Arc::new(Self {
            jobs,
            watches: None,
        })
    }

    /// The same, with a watcher set - the other half of what the parent lists.
    pub(crate) fn watching(jobs: Vec<JobView>, watches: Arc<Monitors>) -> Arc<Self> {
        Arc::new(Self {
            jobs,
            watches: Some(watches),
        })
    }
}

impl ProcessHost for ChildTable {
    fn describe(&self) -> String {
        "a child's table in memory".into()
    }

    fn spawn(&self, _req: &SpawnRequest) -> Result<JobId, ExecError> {
        Err(ExecError::NoScopes("a fixture starts nothing".into()))
    }

    fn arm_deadline(&self, _job: &JobId, _after: Duration) {}

    fn wait_job(&self, _job: &JobId, _deadline: Duration) -> Result<Waited, ExecError> {
        Ok(Waited::NeverStarted {
            waited_for_presence: Duration::ZERO,
        })
    }

    fn wait_scope(&self, _scope: &ScopeId, _deadline: Duration) -> Result<Waited, ExecError> {
        Ok(Waited::NeverStarted {
            waited_for_presence: Duration::ZERO,
        })
    }

    fn job(&self, job: &JobId) -> Option<JobView> {
        self.jobs.iter().find(|j| j.id == *job).cloned()
    }

    fn jobs(&self) -> Vec<JobView> {
        self.jobs.clone()
    }

    fn output(&self, job: &JobId, _from: u64, _limit: usize) -> Result<OutputSlice, ExecError> {
        Err(ExecError::NoSuchJob(job.0.clone()))
    }

    fn kill_job_as(&self, job: &JobId, _by: &str) -> Result<Reaping, ExecError> {
        Err(ExecError::NoSuchJob(job.0.clone()))
    }

    fn end_scope(&self, _scope: &ScopeId) -> Result<Reaping, ExecError> {
        Err(ExecError::NoScopes("a fixture ends nothing".into()))
    }

    fn promote(
        &self,
        _job: &JobId,
        _to: ScopeKind,
        _name: Option<&str>,
        _how: letibot_transcript::Backgrounding,
    ) -> Result<letibot_tools::exec::Promotion, ExecError> {
        Err(ExecError::NoScopes("a fixture promotes nothing".into()))
    }

    fn scopes(&self) -> Vec<ScopeId> {
        Vec::new()
    }

    fn reap_log(&self) -> Vec<Reaping> {
        Vec::new()
    }

    fn promotions(&self) -> Vec<letibot_tools::exec::Promotion> {
        Vec::new()
    }

    fn protected(&self) -> Vec<Protected> {
        Vec::new()
    }

    fn scope_for(&self, _kind: ScopeKind, _name: Option<&str>) -> Result<ScopeId, ExecError> {
        Err(ExecError::NoScopes("a fixture opens no scope".into()))
    }

    fn is_the_operators_run(&self, _job: &JobId) -> bool {
        false
    }

    fn monitors(&self) -> Option<&Arc<Monitors>> {
        self.watches.as_ref()
    }
}
