//! A `job_wait` on a job the LIVE table no longer holds, and the session's record explains: the
//! wait ends, and it ends with the word the record carries.
//!
//! A daemon's restart writes `lost at restart` over a job it never adopted (the process died with
//! the daemon that held it, and nothing will ever report a state for it). The tool was handed only
//! the process table, so the call answered `no job called j…` and a model that had a handle from
//! before the restart kept retrying it. The table in memory here holds ONE job, and never the one
//! asked for, so this measures the answer and not a box.

use std::sync::Arc;
use std::time::Duration;

use letibot_transcript::{ToolCall, ToolOutcome};

use crate::ToolResult;
use crate::backend::{BackendError, Command, DirEntry, ExecBackend, Output};
use crate::builtins::jobs::JobWait;
use crate::events::RecordingToolSink;
use crate::exec::{
    ExecError, JobId, JobView, OutputSlice, ProcessHost, Protected, Reaping, ScopeId, ScopeKind,
    SpawnRequest, Waited,
};
use crate::runtime::{Registry, ToolRuntime};

/// The store's word for a job a restart cut off - the same constant `crates/tokencore` writes.
const LOST: &str = letibot_tokencore::store::LOST_AT_RESTART;

/// A process table that holds nothing: every handle is a job this daemon did not adopt.
#[derive(Clone, Copy)]
struct Empty;

impl ProcessHost for Empty {
    fn describe(&self) -> String {
        "a table with nothing in it".into()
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

    fn job(&self, _job: &JobId) -> Option<JobView> {
        None
    }

    fn jobs(&self) -> Vec<JobView> {
        Vec::new()
    }

    fn output(&self, job: &JobId, _from: u64, _limit: usize) -> Result<OutputSlice, ExecError> {
        Err(ExecError::NoSuchJob(job.0.clone()))
    }

    fn kill_job_as(&self, job: &JobId, _by: &str) -> Result<Reaping, ExecError> {
        Err(ExecError::NoSuchJob(job.0.clone()))
    }

    fn end_scope(&self, scope: &ScopeId) -> Result<Reaping, ExecError> {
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
}

/// A backend over that empty table, and nothing else.
struct On(Empty);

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
        "a session with no processes".into()
    }

    fn processes(&self) -> Option<&dyn ProcessHost> {
        Some(&self.0)
    }

    fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
        Some(Arc::new(self.0))
    }
}

/// One `job_wait` through the model's door. `fates` is what this session's record says, or `None`
/// for a runtime nobody wired - the shape every fixture without a store has.
fn wait(job: &str, fates: Option<&'static str>) -> ToolResult {
    let mut reg = Registry::new();
    reg.register(Box::new(JobWait)).unwrap();
    let mut rt = ToolRuntime::new(reg, Box::new(On(Empty)));
    if let Some(state) = fates {
        rt = rt.with_job_fates(Arc::new(move |asked: &str| {
            (asked == "j19836").then(|| state.to_string())
        }));
    }
    let mut sink = RecordingToolSink::default();
    rt.invoke(
        "t1",
        &ToolCall {
            id: "call_1".into(),
            name: "job_wait".into(),
            arguments: format!(r#"{{"job":"{job}"}}"#),
        },
        &mut sink,
    )
}

/// The operator's item: a job a restart lost ends the wait, in words a model can act on. It was a
/// `no job called j19836` refusal, so the handle stayed in the plan and the call was retried.
#[test]
fn a_job_lost_at_the_restart_ends_the_wait_and_says_so() {
    let r = wait("j19836", Some(LOST));
    eprintln!("--- what the model reads ---\n{}\n---", r.payload);
    assert!(
        matches!(r.outcome, ToolOutcome::Ok),
        "the wait is OVER - not a failed call: {:?}",
        r.outcome
    );
    assert!(
        r.payload.contains("LOST AT THE RESTART") && r.payload.contains("will not report"),
        "the record's own word, and that nothing is coming: {}",
        r.payload
    );
    assert!(
        r.payload.contains("no result is coming"),
        "a wait that ends must say whether the result will follow: {}",
        r.payload
    );
    assert!(
        !r.payload.contains("no job called"),
        "the handle is the session's own, not a stranger: {}",
        r.payload
    );
}

/// A job the record says ENDED with its own word ends the wait with that word: the table forgot it,
/// the store did not, and a model that reads `exited 0` knows what happened.
#[test]
fn a_job_the_record_says_ended_ends_the_wait_with_its_word() {
    let r = wait("j19836", Some("exited 0"));
    assert!(matches!(r.outcome, ToolOutcome::Ok), "{:?}", r.outcome);
    assert!(
        r.payload.contains("had already exited 0"),
        "the ending the record kept: {}",
        r.payload
    );
}

/// And a handle NEITHER the table nor the record holds keeps the refusal it had: an absence is not
/// an ending, and a runtime with nothing wired reads exactly as it did.
#[test]
fn a_handle_the_record_never_heard_of_still_refuses() {
    let r = wait("j404", Some(LOST));
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    assert!(
        !r.payload.contains("lost at the restart"),
        "a stranger is not given an ending, and this one is not the session's: {}",
        r.payload
    );
    // And the same with the seam unwired, which is every runtime with no store.
    let r = wait("j19836", None);
    assert!(
        matches!(r.outcome, ToolOutcome::Failed { .. }),
        "{:?}",
        r.outcome
    );
    assert!(
        !r.payload.contains("lost at the restart"),
        "an unwired runtime answers exactly as it did: {}",
        r.payload
    );
}
