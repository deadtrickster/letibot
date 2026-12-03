//! The model's door to a job tool, over the real gate: what `Tool::owns_target` settles with no
//! card, and what it leaves to the ladder. A table in memory stands in for the process host.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use letibot_transcript::{ToolCall, ToolOutcome};

use crate::adjudicate::{
    AdjudicatedGate, AdjudicationDecision, AdjudicationRequest, AskAdjudicator,
};
use crate::backend::{BackendError, Command, DirEntry, ExecBackend, Output};
use crate::builtins::jobs::{JobExtend, JobKill, JobResume};
use crate::builtins::task::{ChildName, LostChild, TaskRunner, TaskSpec, TaskStatus};
use crate::events::RecordingToolSink;
use crate::exec::{
    ExecError, JobId, JobState, JobView, MemoryCap, OutputSlice, ProcessHost, Protected, Reaped,
    Reaping, ScopeId, ScopeKind, SpawnRequest, Waited,
};
use crate::intent::Surroundings;
use crate::mode::Mode;
use crate::result::ToolResult;
use crate::runtime::{Registry, Tool, ToolRuntime};

// ------------------------------------------------------------------ fixtures

/// The session's job table, as a host the tools can read: a few jobs, what was killed, and which
/// of them is the operator's own run. Nothing here starts a process.
#[derive(Default)]
struct Table {
    jobs: Vec<JobView>,
    /// The jobs a person is answering: started from the console, stdin held.
    operators: Vec<String>,
    ended: Mutex<Vec<String>>,
}

/// The session scope every fixture job is under, so a kill of the scope is a kill of them.
fn session_scope() -> ScopeId {
    ScopeId {
        kind: ScopeKind::Session,
        name: "s".into(),
        path: PathBuf::from("/sys/fs/cgroup/letibot/s"),
    }
}

fn a_job(id: &str, slug: Option<&str>) -> JobView {
    JobView {
        id: JobId(id.into()),
        command: "cargo test".into(),
        slug: slug.map(str::to_string),
        // The job's own cgroup, under its owner's, as the real host opens it.
        scope: ScopeId {
            kind: ScopeKind::Session,
            name: format!("job-{id}"),
            path: session_scope().path.join(format!("job-{id}")),
        },
        owner: session_scope(),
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
        holding: None,
        io: None,
        io_marks: Default::default(),
    }
}

impl Table {
    /// Two jobs of the model's, one of them named.
    fn two_jobs() -> Table {
        Table {
            jobs: vec![a_job("j65", None), a_job("j66", Some("release-build"))],
            ..Default::default()
        }
    }

    fn killed(&self) -> Vec<String> {
        self.ended.lock().unwrap().clone()
    }
}

impl ProcessHost for Table {
    fn describe(&self) -> String {
        "a table in memory".into()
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
        let Some(view) = self.job(job) else {
            return Err(ExecError::NoSuchJob(job.0.clone()));
        };
        self.ended.lock().unwrap().push(job.0.clone());
        Ok(reaping(
            view.scope,
            vec![Reaped {
                pid: 1,
                comm: "cargo".into(),
                cmdline: "cargo test".into(),
            }],
        ))
    }

    fn end_scope(&self, scope: &ScopeId) -> Result<Reaping, ExecError> {
        self.ended.lock().unwrap().push(scope.to_string());
        Ok(reaping(scope.clone(), Vec::new()))
    }

    fn promote(
        &self,
        _job: &JobId,
        _to: ScopeKind,
        _name: Option<&str>,
        _how: letibot_transcript::Backgrounding,
    ) -> Result<crate::exec::Promotion, ExecError> {
        Err(ExecError::NoScopes("a fixture promotes nothing".into()))
    }

    fn scopes(&self) -> Vec<ScopeId> {
        vec![session_scope(), scope_of(ScopeKind::Turn, "t1")]
    }

    fn reap_log(&self) -> Vec<Reaping> {
        Vec::new()
    }

    fn promotions(&self) -> Vec<crate::exec::Promotion> {
        Vec::new()
    }

    fn protected(&self) -> Vec<Protected> {
        Vec::new()
    }

    fn scope_for(&self, _kind: ScopeKind, _name: Option<&str>) -> Result<ScopeId, ExecError> {
        Err(ExecError::NoScopes("a fixture opens no scope".into()))
    }

    fn is_the_operators_run(&self, job: &JobId) -> bool {
        self.operators.contains(&job.0)
    }
}

fn scope_of(kind: ScopeKind, name: &str) -> ScopeId {
    ScopeId {
        kind,
        name: name.into(),
        path: PathBuf::from(format!("/sys/fs/cgroup/letibot/{name}")),
    }
}

fn reaping(scope: ScopeId, observed: Vec<Reaped>) -> Reaping {
    Reaping {
        scope,
        at: SystemTime::now(),
        mechanism: "the fixture",
        observed,
        survivors: Vec::new(),
        waited: Duration::ZERO,
        removed: true,
        note: None,
    }
}

/// A backend over the table, and nothing else: no file, no command.
struct On(Arc<Table>);

impl ExecBackend for On {
    fn run(&self, _cmd: &Command) -> Result<Output, BackendError> {
        Err(BackendError::Unsupported("run"))
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>, BackendError> {
        Err(BackendError::NotFound("a fixture".into()))
    }

    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("write"))
    }

    fn processes(&self) -> Option<&dyn ProcessHost> {
        Some(self.0.as_ref())
    }

    fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
        Some(self.0.clone())
    }

    fn list(&self, _path: &str) -> Result<Vec<DirEntry>, BackendError> {
        Ok(Vec::new())
    }

    fn stat(&self, _path: &str) -> Option<DirEntry> {
        None
    }

    fn describe(&self) -> String {
        "a session over a table in memory".into()
    }
}

/// A runner whose only facts are its children - which are this session's and which are a
/// sibling's - and the handles it was asked to stop.
struct Tree {
    children: Vec<ChildName>,
    stopped: Mutex<Vec<String>>,
}

fn a_child(handle: &str, slug: Option<&str>, own: bool) -> ChildName {
    ChildName {
        handle: handle.into(),
        slug: slug.map(str::to_string),
        own,
        lost: None,
    }
}

impl TaskRunner for Tree {
    fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
        Err("a fixture starts nothing".into())
    }

    fn collect(&self, _handle: &str, _timeout: Duration) -> TaskStatus {
        TaskStatus::Unknown
    }

    fn children(&self) -> Vec<ChildName> {
        self.children.clone()
    }

    fn kill(&self, handle: &str) -> Result<String, String> {
        if self.children.iter().any(|c| c.handle == handle) {
            self.stopped.lock().unwrap().push(handle.to_string());
            return Ok(format!("`{handle}` was stopped"));
        }
        Err(format!("no subagent `{handle}` in this session"))
    }
}

fn call(name: &str, args: &str) -> ToolCall {
    ToolCall {
        id: format!("call_{name}"),
        name: name.into(),
        arguments: args.into(),
    }
}

/// The model's door over the job tools, at `mode`, with a gate whose adjudicator counts what it
/// is asked and answers `allow` to each. The counter is the fact every test here is about.
fn runtime(
    mode: Mode,
    table: Arc<Table>,
    tasks: Option<Arc<Tree>>,
) -> (ToolRuntime, Arc<AtomicUsize>) {
    let asks = Arc::new(AtomicUsize::new(0));
    let n = asks.clone();
    let adj = AskAdjudicator::new("fixed", move |req: &AdjudicationRequest| {
        n.fetch_add(1, Ordering::SeqCst);
        req.options
            .iter()
            .find(|o| o.kind.admits())
            .map(|o| AdjudicationDecision::selected(req, &o.id, "human:fixture", "because"))
    });
    let gate = AdjudicatedGate::new(Box::new(adj))
        .with_mode(mode)
        .with_surroundings(Surroundings {
            workspace: Some("/w".into()),
            ..Default::default()
        });
    let mut reg = Registry::new();
    let kill = match tasks {
        Some(t) => JobKill::with_tasks(t),
        None => JobKill::new(),
    };
    reg.register(Box::new(kill)).unwrap();
    reg.register(Box::new(JobExtend)).unwrap();
    reg.register(Box::new(JobResume)).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(On(table))).with_gate(Box::new(gate));
    (rt, asks)
}

fn said(r: &ToolResult) -> &str {
    &r.payload
}

// -------------------------------------------------------------------- tests

/// `always-ask` is the point that asks about every command, and the one the ruling changes: a job
/// the session started is its own to stop, and nobody is put in front of that.
#[test]
fn a_kill_of_the_sessions_own_job_runs_with_nobody_asked() {
    for mode in [
        Mode::ALWAYS_ASK,
        Mode::WRITES_ALLOWED,
        Mode::AUTO,
        Mode::AUTO_EDITS,
    ] {
        let table = Arc::new(Table::two_jobs());
        let (rt, asks) = runtime(mode, table.clone(), None);
        let mut sink = RecordingToolSink::default();
        let r = rt.invoke("t1", &call("job_kill", r#"{"job":"j65"}"#), &mut sink);
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}: {r:?}", mode.name);
        assert!(
            said(&r).contains("the job was: j65"),
            "{}: {}",
            mode.name,
            said(&r)
        );
        assert_eq!(table.killed(), vec!["j65"], "{}", mode.name);
        assert_eq!(
            asks.load(Ordering::SeqCst),
            0,
            "{}: nobody was asked",
            mode.name
        );

        // And by the name the agent stated, which is the same job.
        let r = rt.invoke(
            "t1",
            &call("job_kill", r#"{"job":"release-build"}"#),
            &mut sink,
        );
        assert!(matches!(r.outcome, ToolOutcome::Ok), "{}: {r:?}", mode.name);
        assert_eq!(table.killed(), vec!["j65", "j66"], "{}", mode.name);
        assert_eq!(asks.load(Ordering::SeqCst), 0, "{}", mode.name);
    }
}

/// A handle nothing here holds is not the session's, and the gate judges it as it did before: the
/// point asks, and the tool - once allowed - says there is no such job.
#[test]
fn a_kill_naming_what_this_session_did_not_start_is_asked_about() {
    let table = Arc::new(Table::two_jobs());
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, table.clone(), None);
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke(
        "t1",
        &call("job_kill", r#"{"job":"s-other-session-sub-3"}"#),
        &mut sink,
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        1,
        "the point asks, as it always did"
    );
    match &r.outcome {
        ToolOutcome::Failed { reason } => {
            assert!(
                reason.contains("no job called `s-other-session-sub-3`"),
                "{reason}"
            )
        }
        other => panic!("once allowed, the tool says there is no such job: {other:?}"),
    }
    assert!(
        table.killed().is_empty(),
        "nothing of this session's was named"
    );
}

/// The operator's own run sits in the same table, and it is not the model's to stop unasked: the
/// host says which job a person is answering, and the gate asks about that one.
#[test]
fn the_operators_own_run_is_not_the_sessions_to_stop_unasked() {
    let table = Arc::new(Table {
        operators: vec!["j65".into()],
        ..Table::two_jobs()
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, table.clone(), None);
    let mut sink = RecordingToolSink::default();
    rt.invoke("t1", &call("job_kill", r#"{"job":"j65"}"#), &mut sink);
    assert_eq!(
        asks.load(Ordering::SeqCst),
        1,
        "a person's run is asked about"
    );
    assert_eq!(
        table.killed(),
        vec!["j65"],
        "and the fixture's person allowed it"
    );
}

/// A scope is the session's own while nothing a person is answering runs in it: the turn scope is
/// the one the operator's console shares with the model's.
#[test]
fn a_scope_is_its_own_while_no_persons_run_is_in_it() {
    let table = Arc::new(Table::two_jobs());
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, table.clone(), None);
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke("t1", &call("job_kill", r#"{"scope":"session"}"#), &mut sink);
    assert!(matches!(r.outcome, ToolOutcome::Ok), "{r:?}");
    assert_eq!(asks.load(Ordering::SeqCst), 0);
    assert_eq!(table.killed(), vec!["session.s".to_string()]);

    let held = Arc::new(Table {
        operators: vec!["j65".into()],
        ..Table::two_jobs()
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, held, None);
    rt.invoke("t1", &call("job_kill", r#"{"scope":"session"}"#), &mut sink);
    assert_eq!(
        asks.load(Ordering::SeqCst),
        1,
        "a person's run is in it, so it asks"
    );
}

/// A subagent this session started is its own; a sibling's, resolved through the tree's shared
/// slot table just as readily, is not.
#[test]
fn a_subagent_this_session_started_is_its_own_and_a_siblings_is_not() {
    let tree = Arc::new(Tree {
        children: vec![
            a_child("s-me-sub-1", Some("fix-login"), true),
            a_child("s-sibling-sub-2", Some("the-other-fix"), false),
        ],
        stopped: Mutex::new(Vec::new()),
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::two_jobs()), Some(tree));
    let mut sink = RecordingToolSink::default();

    let r = rt.invoke(
        "t1",
        &call("job_kill", r#"{"job":"s-me-sub-1"}"#),
        &mut sink,
    );
    assert!(
        said(&r).contains("`s-me-sub-1` was stopped"),
        "{}",
        said(&r)
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        0,
        "its own child: nobody asked"
    );

    let r = rt.invoke(
        "t1",
        &call("job_kill", r#"{"job":"the-other-fix"}"#),
        &mut sink,
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        1,
        "a sibling's child is asked about"
    );
    assert!(
        said(&r).contains("`s-sibling-sub-2` was stopped"),
        "{}",
        said(&r)
    );
}

/// A child with no record and no slot - one the daemon lost - is still this session's, and the
/// tool's own answer about it is what comes back.
#[test]
fn a_lost_child_of_this_session_is_its_own() {
    let mut lost = a_child("s-lost", None, true);
    lost.lost = Some(LostChild::Stopped("before it wrote a single row".into()));
    let tree = Arc::new(Tree {
        children: vec![lost],
        stopped: Mutex::new(Vec::new()),
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::two_jobs()), Some(tree));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke("t1", &call("job_kill", r#"{"job":"s-lost"}"#), &mut sink);
    assert_eq!(asks.load(Ordering::SeqCst), 0);
    assert!(said(&r).contains("`s-lost` was stopped"), "{}", said(&r));
}

/// `job_extend` and `job_resume` decide what the session's own job does next, by the same rule.
#[test]
fn extend_and_resume_follow_the_job() {
    let table = Arc::new(Table {
        jobs: vec![a_job("j65", None), a_job("j67", Some("frozen"))],
        ..Default::default()
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, table, None);
    let mut sink = RecordingToolSink::default();
    rt.invoke("t1", &call("job_extend", r#"{"job":"j65"}"#), &mut sink);
    rt.invoke("t1", &call("job_resume", r#"{"job":"frozen"}"#), &mut sink);
    assert_eq!(asks.load(Ordering::SeqCst), 0, "the session's own jobs");
    rt.invoke("t1", &call("job_extend", r#"{"job":"j99"}"#), &mut sink);
    rt.invoke("t1", &call("job_resume", r#"{"job":"j99"}"#), &mut sink);
    assert_eq!(
        asks.load(Ordering::SeqCst),
        2,
        "a job nothing here holds is asked about"
    );
}

/// The tools' own answer to the gate's question, case by case: what counts as the session's and
/// what does not.
#[test]
fn what_the_tools_say_is_theirs() {
    let backend = On(Arc::new(Table::two_jobs()));
    let kill = JobKill::new();
    assert!(kill.owns_target(&backend, &serde_json::json!({"job": "j65"})));
    assert!(kill.owns_target(&backend, &serde_json::json!({"job": "release-build"})));
    assert!(kill.owns_target(&backend, &serde_json::json!({"scope": "turn"})));
    assert!(!kill.owns_target(&backend, &serde_json::json!({"job": "j99"})));
    assert!(!kill.owns_target(&backend, &serde_json::json!({"scope": "nope"})));
    assert!(!kill.owns_target(&backend, &serde_json::json!({})));
    assert!(!JobExtend.owns_target(&backend, &serde_json::json!({"job": "j99"})));
    assert!(JobResume.owns_target(&backend, &serde_json::json!({"job": "j66"})));
    assert!(!JobResume.owns_target(&backend, &serde_json::json!({})));
}
