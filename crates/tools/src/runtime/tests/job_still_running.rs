//! What a model reads when it asks for the output of a job that has NOT ended: how long that job
//! has been going, and the promise that its end arrives without a wait of the reader's own.
//!
//! Both halves sit in one sentence: without an age fifty seconds cannot be told from ten minutes,
//! and without the promise the next call is another `sleep` in front of the same file. A table in
//! memory stands in for the host, so this tests the sentence rather than a box.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use letibot_transcript::{ToolCall, ToolOutcome};

use crate::backend::{BackendError, Command, DirEntry, ExecBackend, Output};
use crate::builtins::jobs::JobOutput;
use crate::builtins::{DELIVERED, NO_POLL};
use crate::events::RecordingToolSink;
use crate::exec::{
    ExecError, JobId, JobState, JobView, MemoryCap, OutputSlice, ProcessHost, Protected, ScopeId,
    ScopeKind, SpawnRequest, Waited,
};
use crate::runtime::{Registry, ToolRuntime};

/// One job, one window onto it. Nothing here starts a process.
#[derive(Clone)]
struct Table {
    job: JobView,
    written: &'static str,
}

impl Table {
    /// A job that has been going four minutes and twelve seconds and has said one line.
    fn running(written: &'static str) -> Table {
        Table {
            job: JobView {
                id: JobId("j7988".into()),
                command: "cargo test".into(),
                slug: None,
                scope: ScopeId {
                    kind: ScopeKind::Session,
                    name: "job-j7988".into(),
                    path: PathBuf::from("/sys/fs/cgroup/letibot/s/job-j7988"),
                },
                owner: ScopeId {
                    kind: ScopeKind::Session,
                    name: "s".into(),
                    path: PathBuf::from("/sys/fs/cgroup/letibot/s"),
                },
                cwd: "/".into(),
                pid: 1,
                background: None,
                state: JobState::Running,
                // The age under test: four minutes twelve seconds, as `secs` words it.
                elapsed: Duration::from_secs(252),
                ran_for: None,
                produced: written.len() as u64,
                since_last_output: None,
                memory_cap: MemoryCap::NotAsked,
                memory: None,
                output_file: None,
                env_report: None,
                marks: Vec::new(),
                holding: None,
                io: None,
                io_marks: Default::default(),
            },
            written,
        }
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
        (self.job.id == *job).then(|| self.job.clone())
    }

    fn jobs(&self) -> Vec<JobView> {
        vec![self.job.clone()]
    }

    fn output(&self, job: &JobId, _from: u64, _limit: usize) -> Result<OutputSlice, ExecError> {
        if self.job.id != *job {
            return Err(ExecError::NoSuchJob(job.0.clone()));
        }
        Ok(OutputSlice {
            bytes: self.written.as_bytes().to_vec(),
            from: 0,
            to: self.written.len() as u64,
            produced: self.written.len() as u64,
            dropped: 0,
            retained: self.written.len() as u64,
        })
    }

    fn kill_job_as(&self, job: &JobId, _by: &str) -> Result<crate::exec::Reaping, ExecError> {
        Err(ExecError::NoSuchJob(job.0.clone()))
    }

    fn end_scope(&self, scope: &ScopeId) -> Result<crate::exec::Reaping, ExecError> {
        Err(ExecError::NoScopes(scope.to_string()))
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
        Vec::new()
    }

    fn reap_log(&self) -> Vec<crate::exec::Reaping> {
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
}

/// A backend over the table and nothing else: no file, no command.
struct On(Table);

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

    fn list(&self, _path: &str) -> Result<Vec<DirEntry>, BackendError> {
        Ok(Vec::new())
    }

    fn stat(&self, _path: &str) -> Option<DirEntry> {
        None
    }

    fn describe(&self) -> String {
        "a session over a table in memory".into()
    }

    fn processes(&self) -> Option<&dyn ProcessHost> {
        Some(&self.0)
    }

    fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
        Some(Arc::new(self.0.clone()))
    }
}

fn read_output(table: Table) -> String {
    let mut reg = Registry::new();
    reg.register(Box::new(JobOutput)).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(On(table)));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "call_1".into(),
            name: "job_output".into(),
            arguments: r#"{"job":"j7988"}"#.into(),
        },
        &mut sink,
    );
    // The job IS running, so this is never a failure — but a job that has written nothing answers
    // `Abstained` rather than `Ok`, and both carry the same sentence.
    assert!(
        matches!(r.outcome, ToolOutcome::Ok | ToolOutcome::Abstained { .. }),
        "{r:?}"
    );
    r.payload
}

/// A running job's window says how long the job has been going — the fact that was missing when
/// fifty seconds were read as ten minutes — and says it in the words every job row already uses.
#[test]
fn a_running_jobs_window_carries_its_age_and_the_delivery() {
    let body = read_output(Table::running("compiling 12 crates\n"));
    assert!(
        body.contains("4m12s"),
        "the age of the job is in the answer: {body}"
    );
    assert!(
        body.contains(DELIVERED),
        "the answer says the completion arrives on its own: {body}"
    );
    assert!(
        body.contains(NO_POLL),
        "and says what that means for a clock of the reader's own: {body}"
    );
    // Said once, in one place: the sentence is the tool's, not stitched from two arms.
    assert_eq!(
        body.matches("still running").count(),
        1,
        "one sentence about the state: {body}"
    );
}

/// The other running case — a job that has written nothing yet — is where a poller is waiting, so
/// it carries the age and the promise too.
#[test]
fn a_running_job_with_no_output_says_the_same() {
    let body = read_output(Table::running(""));
    assert!(
        body.contains("4m12s"),
        "a job that has written nothing still says how long it has been going: {body}"
    );
    assert!(
        body.contains(DELIVERED) && body.contains(NO_POLL),
        "and it says the wait is unnecessary: {body}"
    );
}

/// The 3,111 real "nothing yet" answers this tool has returned are only half a fact: the reader
/// still has to decide what to do next, and 213 times it decided on a poll. The answer now spells
/// the call that waits, handle and all — a hint with no call in it is a hint nobody acts on.
#[test]
fn a_running_job_with_no_output_spells_the_call_that_waits() {
    let body = read_output(Table::running(""));
    assert!(
        body.contains("job_output` job=\"j7988\" wait_seconds=30"),
        "the exact call, with the bare id that resolves: {body}"
    );
    assert!(
        body.contains("To wait for its first bytes here instead of reading again"),
        "and what the call is for: {body}"
    );
    // The handle is the id, never the label: only half of a label resolves.
    assert!(
        !body.contains("job=\"j7988 · "),
        "a label must not be handed over as an argument: {body}"
    );
}

/// A `wait_seconds` that is no number at all is refused as a bad argument, not answered as an
/// empty window: *asked to wait, got nothing* is the exact sentence this verb exists to remove.
#[test]
fn a_wait_that_is_no_number_says_so_and_waits_nothing() {
    let mut reg = Registry::new();
    reg.register(Box::new(JobOutput)).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(On(Table::running(""))));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "call_1".into(),
            name: "job_output".into(),
            arguments: r#"{"job":"j7988","wait_seconds":"soon"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "a word where seconds belong is a bad argument: {r:?}"
    );
    assert!(
        r.payload.contains("wait_seconds=30"),
        "and the refusal gives the shape that works: {}",
        r.payload
    );
    assert!(
        r.payload.contains("Nothing was waited for"),
        "and says plainly that nothing happened: {}",
        r.payload
    );
}

/// A `wait_seconds` written as a string is repaired by the argument layer and HONOURED, not
/// refused: the repair is the harness's job, and a refusal here would contradict it.
#[test]
fn a_wait_written_as_a_string_is_repaired_and_waited() {
    let mut reg = Registry::new();
    reg.register(Box::new(JobOutput)).unwrap();
    let rt = ToolRuntime::new(reg, Box::new(On(Table::running(""))));
    let mut sink = RecordingToolSink::default();
    let r = rt.invoke(
        "t1",
        &ToolCall {
            id: "call_1".into(),
            name: "job_output".into(),
            arguments: r#"{"job":"j7988","wait_seconds":"2"}"#.into(),
        },
        &mut sink,
    );
    assert!(
        !matches!(r.outcome, ToolOutcome::Failed { .. }),
        "`\"2\"` reads as 2 and is waited, not refused: {r:?}"
    );
    assert!(
        r.payload.contains("This call waited"),
        "the answer says it waited, so the repair is visible: {}",
        r.payload
    );
}

/// An ENDED job's output read by the model IS its ending reaching the model, and the runtime is
/// told so, so a restart does not list it as unreported. A running job's window is not its ending,
/// so reading it reports nothing.
#[test]
fn a_read_of_an_ended_jobs_output_is_reported_and_a_running_ones_is_not() {
    let read: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let read_it = |table: Table| {
        let seen = Arc::clone(&read);
        let mut reg = Registry::new();
        reg.register(Box::new(JobOutput)).unwrap();
        let rt = ToolRuntime::new(reg, Box::new(On(table))).with_completion_read(Arc::new(
            move |job: &str| {
                seen.lock().expect("the reads").push(job.to_string());
            },
        ));
        let mut sink = RecordingToolSink::default();
        let _ = rt.invoke(
            "t1",
            &ToolCall {
                id: "call_1".into(),
                name: "job_output".into(),
                arguments: r#"{"job":"j7988"}"#.into(),
            },
            &mut sink,
        );
    };
    read_it(Table::running("compiling 12 crates\n"));
    assert!(
        read.lock().expect("the reads").is_empty(),
        "a running job's window was reported as its ending"
    );
    let mut ended = Table::running("done\n");
    ended.job.state = JobState::Exited { code: 0 };
    ended.job.ran_for = Some(Duration::from_secs(252));
    read_it(ended);
    assert_eq!(
        *read.lock().expect("the reads"),
        vec!["j7988".to_string()],
        "the reading of an ended job's output was not reported"
    );
}

/// The two sentences are one rule, not two vocabularies: the wording the gate refuses a poll with
/// is the wording the tools promise with.
#[test]
fn the_promise_names_the_shape_the_gate_refuses() {
    assert!(
        NO_POLL.contains("sleep"),
        "the sentence names a `sleep`, which is what the model reaches for"
    );
    assert!(
        NO_POLL.contains("do not build your own clock"),
        "the same words the `bash` backgrounding result says"
    );
}
