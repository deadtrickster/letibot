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
use crate::builtins::jobs::{JobExtend, JobKill, JobList, JobResume};
use crate::builtins::task::{
    ChildHost, ChildName, LostChild, StopBy, TaskRunner, TaskSpec, TaskStatus,
};
use crate::events::RecordingToolSink;
use crate::exec::{
    ExecError, JobId, JobState, JobView, MemoryCap, Monitors, OutputSlice, PortState, ProcessHost,
    Protected, Reaped, Reaping, ScopeId, ScopeKind, SpawnRequest, Waited, Watch,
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
    /// This host's watchers. `None` is a host with no monitor mechanism at all, which the listing
    /// says differently from "it has none" — so a test about a CHILD's watches leaves the parent's
    /// `None` and gives only the child a `Some`.
    watches: Option<Arc<Monitors>>,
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
        marks: Vec::new(),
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

    fn monitors(&self) -> Option<&Arc<Monitors>> {
        self.watches.as_ref()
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
/// sibling's - the handles it was asked to stop, and the process tables of the ones still here
/// (the half `job_list` reads to answer what the tree is holding).
struct Tree {
    children: Vec<ChildName>,
    stopped: Mutex<Vec<String>>,
    hosts: Vec<ChildHost>,
}

/// A runner that records WHICH stop door it was reached through, and with what cause. `job_kill`
/// has one fact to get right about a child: whether a PERSON stood at it or the session did. The
/// only carrier of that fact between the tool and the runner is the method it called and the
/// `StopBy` it handed over, so a fixture about that must be a runner that can tell the two apart.
#[derive(Default)]
struct Doorman {
    stops: Mutex<Vec<String>>,
}

impl Doorman {
    fn stops(&self) -> Vec<String> {
        self.stops.lock().unwrap().clone()
    }
}

impl TaskRunner for Doorman {
    fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
        Err("a fixture starts nothing".into())
    }

    fn collect(&self, _handle: &str, _timeout: Duration) -> TaskStatus {
        TaskStatus::Unknown
    }

    fn started(&self) -> Vec<String> {
        vec!["s-1-sub-9".into()]
    }

    fn kill(&self, handle: &str) -> Result<String, String> {
        self.stops
            .lock()
            .unwrap()
            .push(format!("{handle}=inferred-by-the-runner"));
        Ok(format!("`{handle}` was stopped"))
    }

    fn kill_by(&self, handle: &str, by: StopBy) -> Result<String, String> {
        self.stops
            .lock()
            .unwrap()
            .push(format!("{handle}={}", by.as_word()));
        Ok(format!("`{handle}` was stopped"))
    }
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

    fn child_hosts(&self) -> Vec<ChildHost> {
        self.hosts.clone()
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
    tasks: Option<Arc<dyn TaskRunner>>,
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
    let (kill, list) = match tasks {
        Some(t) => (JobKill::with_tasks(t.clone()), JobList::with_tasks(t)),
        None => (JobKill::new(), JobList::new()),
    };
    reg.register(Box::new(kill)).unwrap();
    reg.register(Box::new(list)).unwrap();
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
        hosts: Vec::new(),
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
        hosts: Vec::new(),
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

// ---------------------------------------------------------------- children's work

/// A finished backgrounded job: `background` says it was one, so the listing calls it settled
/// rather than a one-shot command nobody needs to be told about twice.
fn settled_job(id: &str) -> JobView {
    JobView {
        background: Some(letibot_transcript::Backgrounding::Asked),
        state: JobState::Exited { code: 0 },
        ..a_job(id, None)
    }
}

/// A one-shot that ran and ended: no `background`, so a child's own history and nothing more.
fn oneshot_job(id: &str) -> JobView {
    JobView {
        state: JobState::Exited { code: 0 },
        ..a_job(id, None)
    }
}

/// One child's process table, as the parent sees it: the child's own jobs, and its watchers when
/// the test is about those.
fn child(
    slug: &str,
    handle: &str,
    jobs: Vec<JobView>,
    watches: Option<Arc<Monitors>>,
) -> ChildHost {
    ChildHost {
        label: format!("{slug} · {handle}"),
        host: Arc::new(Table {
            jobs,
            watches,
            ..Default::default()
        }),
        ended: None,
    }
}

/// A child's watch, live: a port, so the rule needs neither a job to follow nor the filesystem.
fn child_watch() -> Arc<Monitors> {
    let w = Arc::new(Monitors::new());
    w.declare(
        "api-up",
        session_scope(),
        Watch::Port {
            port: 8080,
            want: PortState::Listening,
        },
        None,
        "",
        Duration::from_secs(600),
        false,
    )
    .expect("a port watch is declarable");
    w
}

/// The listing a session with nothing of its own running, and a child running one job, answers:
/// the sentence says *of your own*, and the child's row is in the DEFAULT listing - the operator's
/// report was that `job_list` said "Nothing is running" while the tree was busy.
#[test]
fn a_running_childs_job_is_listed_when_nothing_of_ones_own_is() {
    let tree = Arc::new(Tree {
        children: vec![a_child("s-me-sub-1", Some("build"), true)],
        stopped: Mutex::new(Vec::new()),
        hosts: vec![child("build", "j-child", vec![a_job("j8935", None)], None)],
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::default()), Some(tree));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke("t1", &call("job_list", "{}"), &mut sink);
    let text = said(&r);
    assert_eq!(asks.load(Ordering::SeqCst), 0, "a read asks nobody");
    assert!(
        text.contains("Nothing of your own is running"),
        "the old sentence was false for the tree: {text}"
    );
    assert!(
        text.contains("build · j-child"),
        "whose work it is must be in the row: {text}"
    );
    assert!(
        text.contains("1 open job") && text.contains("j8935"),
        "the child's job is listed by default: {text}"
    );
    assert!(
        text.contains("child:   build · j-child"),
        "and the field carries the child, not only the prose: {text}"
    );
    assert!(
        text.contains("A child's handle is NOT yours"),
        "the read-only sentence is said with it: {text}"
    );
    // Under a `scope`, no child rows: that word names one of THIS session's scopes, and a
    // child's jobs live in the child's own.
    let scoped_r = rt.invoke("t1", &call("job_list", r#"{"scope":"session"}"#), &mut sink);
    let scoped = said(&scoped_r);
    assert!(
        !scoped.contains("j-child"),
        "a scoped listing is this session's scopes only: {scoped}"
    );
}

/// A child's finished one-shot commands are the child's own history: not listed, not even under
/// `all`, which is what the child's own `job_list` already answers.
#[test]
fn a_childs_finished_one_shot_is_never_listed_to_its_parent() {
    let tree = Arc::new(Tree {
        children: vec![a_child("s-me-sub-1", Some("build"), true)],
        stopped: Mutex::new(Vec::new()),
        hosts: vec![child(
            "build",
            "j-child",
            vec![oneshot_job("j1"), oneshot_job("j2")],
            None,
        )],
    });
    let (rt, _) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::default()), Some(tree));
    let mut sink = RecordingToolSink::default();
    for args in ["{}", r#"{"all":true}"#] {
        let r = rt.invoke("t1", &call("job_list", args), &mut sink);
        let text = said(&r);
        assert!(
            !text.contains("j-child") && !text.contains("j1"),
            "a child's history is not the parent's listing ({args}): {text}"
        );
    }
    // With no child rows at all, the opening sentence is the plain one - nothing to point below.
    let plain = rt.invoke("t1", &call("job_list", "{}"), &mut sink);
    let text = said(&plain);
    assert!(
        !text.contains("Nothing of your own") && !text.contains("children"),
        "a session whose child holds nothing is answered as it always was: {text}"
    );
}

/// A child's backgrounded job - the kind whose completion nobody else will deliver - comes with
/// `all`, the same rule the parent's own rows follow.
#[test]
fn a_childs_settled_backgrounded_job_comes_only_with_all() {
    let tree = Arc::new(Tree {
        children: vec![a_child("s-me-sub-1", Some("build"), true)],
        stopped: Mutex::new(Vec::new()),
        hosts: vec![child(
            "build",
            "j-child",
            vec![settled_job("j7"), a_job("j8", None)],
            None,
        )],
    });
    let (rt, _) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::default()), Some(tree));
    let mut sink = RecordingToolSink::default();
    let got = rt.invoke("t1", &call("job_list", "{}"), &mut sink);
    let text = said(&got);
    assert!(text.contains("j8"), "the running one is there: {text}");
    assert!(
        !text.contains("j7"),
        "the settled one is not, by default: {text}"
    );
    let got = rt.invoke("t1", &call("job_list", r#"{"all":true}"#), &mut sink);
    let text = said(&got);
    assert!(
        text.contains("j7"),
        "`all` adds a child's backgrounded jobs: {text}"
    );
}

/// A child's watchers ride the same rule: live by default, retired only under `all`.
#[test]
fn a_childs_monitors_come_with_the_same_rule_as_its_jobs() {
    let watches = child_watch();
    let tree = Arc::new(Tree {
        children: vec![a_child("s-me-sub-1", Some("build"), true)],
        stopped: Mutex::new(Vec::new()),
        hosts: vec![child("build", "j-child", Vec::new(), Some(watches.clone()))],
    });
    let (rt, _) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::default()), Some(tree));
    let mut sink = RecordingToolSink::default();
    let got = rt.invoke("t1", &call("job_list", "{}"), &mut sink);
    let text = said(&got);
    assert!(
        text.contains("api-up") && text.contains("child: build · j-child"),
        "a live watch is listed by default, and named to its child: {text}"
    );

    // Retire it: a settled firing follows the `all` rule, not the default one.
    watches.retire("api-up", "the test").expect("it was live");
    let got = rt.invoke("t1", &call("job_list", "{}"), &mut sink);
    let text = said(&got);
    assert!(
        !text.contains("api-up"),
        "a fired watch is out of the default listing: {text}"
    );
    let got = rt.invoke("t1", &call("job_list", r#"{"all":true}"#), &mut sink);
    let text = said(&got);
    assert!(
        text.contains("api-up") && text.contains("child: build · j-child"),
        "`all` says it fired, and whose it was: {text}"
    );
}

/// A session with no children says nothing about children: the section is not printed empty, and
/// a runner that answers nothing (the default, as the plain tool set has) behaves the same.
#[test]
fn a_session_with_no_children_says_nothing_about_children() {
    let tree = Arc::new(Tree {
        children: Vec::new(),
        stopped: Mutex::new(Vec::new()),
        hosts: Vec::new(),
    });
    let (rt, _) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::default()), Some(tree));
    let mut sink = RecordingToolSink::default();
    let got = rt.invoke("t1", &call("job_list", r#"{"all":true}"#), &mut sink);
    let text = said(&got);
    assert!(!text.contains("children"), "{text}");

    let (rt, _) = runtime(Mode::ALWAYS_ASK, Arc::new(Table::default()), None);
    let got = rt.invoke("t1", &call("job_list", r#"{"all":true}"#), &mut sink);
    let text = said(&got);
    assert!(!text.contains("children"), "{text}");
}

/// A child's row is the child's: the parent may read it and may not stop it. `job_kill` at the
/// parent never looks in a child's table, so a handle that exists only there is not the parent's.
#[test]
fn a_childs_handle_is_not_the_parents_to_kill() {
    let tree = Arc::new(Tree {
        children: vec![a_child("s-me-sub-1", Some("build"), true)],
        stopped: Mutex::new(Vec::new()),
        hosts: vec![child("build", "j-child", vec![a_job("j8935", None)], None)],
    });
    // The parent has work of its own, so the refusal is about the handle rather than about an empty
    // table - which is the shape the real complaint had: a parent that could see `j8935` and asked
    // for it by name.
    let table = Arc::new(Table {
        jobs: vec![a_job("j-own", None)],
        ..Default::default()
    });
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, table.clone(), Some(tree));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke("t1", &call("job_kill", r#"{"job":"j8935"}"#), &mut sink);
    assert_eq!(
        asks.load(Ordering::SeqCst),
        1,
        "not the session's own, so the gate asks, as before"
    );
    let text = said(&r);
    assert!(
        matches!(&r.outcome, letibot_transcript::ToolOutcome::Failed { reason }
            if reason == "no job called `j8935`"),
        "a child's handle is a miss in the parent's table, which holds only its own job: {text}"
    );
    assert!(
        text.contains("j-own") && !text.contains("j-child"),
        "the table it looked in is its own, and the child's handle for its own job is nowhere: {text}"
    );
    assert!(table.killed().is_empty());
}

/// A person's `job_kill` on a subagent is a PERSON's act, and the row must say so: the base handed
/// every stop to the runner's `kill`, which reads the cause off who owns the child's slot - and the
/// slot's owner is the parent. A person stopping a child through the head went through the PARENT's
/// runtime (the `!` line and a card's verb run there), so the row recorded the parent's act and the
/// resume door refused in the parent's name. The other half matters as much: a call the MODEL made
/// claims no person, and the runner keeps the reading it can support.
#[test]
fn only_a_persons_door_records_a_person_stopping_a_child() {
    let door = Arc::new(Doorman::default());
    let (rt, _) = runtime(
        Mode::ALWAYS_ASK,
        Arc::new(Table::default()),
        Some(door.clone()),
    );
    let mut sink = RecordingToolSink::default();
    // The person's own door: the call has been through the admission, so the gate is not asked, and
    // the door carries the one fact the row needs - that a person stood at it.
    let r = rt.invoke_as_person("", &call("job_kill", r#"{"job":"s-1-sub-9"}"#), &mut sink);
    assert!(matches!(r.outcome, ToolOutcome::Ok), "{:?}", r.outcome);
    assert_eq!(
        door.stops(),
        vec!["s-1-sub-9=person"],
        "the person's door names a person"
    );
    // The model's door: no person stands at it, so the tool hands over nothing and the runner
    // records what it can support about its own session.
    let r = rt.invoke("t1", &call("job_kill", r#"{"job":"s-1-sub-9"}"#), &mut sink);
    assert!(matches!(r.outcome, ToolOutcome::Ok), "{:?}", r.outcome);
    assert_eq!(
        door.stops()[1..],
        ["s-1-sub-9=inferred-by-the-runner"],
        "a model's call does not claim a person"
    );
}

/// A door that did not say who acted stops no CHILD and files no cause it invented: the ungated
/// entry is the daemon's own work, and `person` is FINAL, so a wrong one would refuse a resume of a
/// stop nobody asked for. Refusing is the direction that cannot cost a conversation.
#[test]
fn an_ungated_door_that_did_not_say_who_acted_stops_no_child() {
    let door = Arc::new(Doorman::default());
    let table = Arc::new(Table::two_jobs());
    let (rt, asks) = runtime(Mode::ALWAYS_ASK, table.clone(), Some(door.clone()));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke_operator("", &call("job_kill", r#"{"job":"s-1-sub-9"}"#), &mut sink);
    assert!(
        matches!(&r.outcome, ToolOutcome::Failed { .. }),
        "an id that is this tree's child is refused rather than run: {r:?}"
    );
    let text = said(&r);
    assert!(
        text.contains("did not say"),
        "the refusal names the missing fact: {text}"
    );
    assert!(
        text.contains("Nothing was stopped"),
        "and says nothing moved: {text}"
    );
    assert!(
        door.stops().is_empty(),
        "no stop reached the runner: {:?}",
        door.stops()
    );
    assert_eq!(
        asks.load(Ordering::SeqCst),
        0,
        "the ungated door asks nobody, refusal included"
    );

    // The refusal is the child's half only. A process job is not a child's fact, so this door keeps
    // it: the same call about a job the table holds still kills it.
    let r = rt.invoke_operator("", &call("job_kill", r#"{"job":"j65"}"#), &mut sink);
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "a job is still a job: {r:?}"
    );
    assert_eq!(
        table.killed(),
        vec!["j65"],
        "the host took the job as it always did"
    );

    // And the person's door says the person, which is the fact the unsaid door would not guess.
    let r = rt.invoke_as_person("", &call("job_kill", r#"{"job":"s-1-sub-9"}"#), &mut sink);
    assert!(matches!(r.outcome, ToolOutcome::Ok), "{r:?}");
    assert_eq!(
        door.stops(),
        vec!["s-1-sub-9=person"],
        "the door that knows is the one that says"
    );
}
