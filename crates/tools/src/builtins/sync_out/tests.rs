//! `sync_out` as a door: what a seat whose backend has no copy-out is told, and that a refusal
//! from the host is said as the reason rather than smoothed into an ok. The door's own work — the
//! bundle, the fetch, the fast-forward — is measured in
//! [`crate::firecode::tests`](crate::firecode::tests), over a stub `firecode`.

use super::*;
use crate::backend::{BackendError, ExecBackend, Output};
use crate::events::RecordingToolSink;
use crate::runtime::{Gate, GateCall, GateDecision, Registry, ToolRuntime};
use letibot_transcript::{ToolCall, ToolOutcome};

/// A session's backend, answering the door with whatever the test names.
struct Guest {
    said: Option<Result<keep::Synced, String>>,
}

impl ExecBackend for Guest {
    fn run(&self, _cmd: &crate::backend::Command) -> Result<Output, BackendError> {
        Err(BackendError::Unsupported("a test backend runs nothing"))
    }

    fn read(&self, _path: &str) -> Result<Vec<u8>, BackendError> {
        Err(BackendError::Unsupported("a test backend reads nothing"))
    }

    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("a test backend writes nothing"))
    }

    fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
        None
    }

    fn list(&self, _path: &str) -> Result<Vec<crate::backend::DirEntry>, BackendError> {
        Ok(Vec::new())
    }

    fn stat(&self, _path: &str) -> Option<crate::backend::DirEntry> {
        None
    }

    fn describe(&self) -> String {
        "a firecode VM holding a copy of /work/child".to_string()
    }

    fn sync_out(&self) -> Option<Result<keep::Synced, String>> {
        self.said.clone()
    }
}

/// One call, admitted: the door asked of `backend`.
fn call(backend: Guest) -> crate::result::ToolResult {
    let mut reg = Registry::new();
    reg.register(Box::new(SyncOut)).expect("the tool registers");
    let rt = ToolRuntime::new(reg, Box::new(backend)).with_gate(Box::new(Admits));
    let mut sink = RecordingToolSink::default();
    rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: SYNC_OUT_TOOL.into(),
            arguments: "{}".into(),
        },
        &mut sink,
    )
}

/// The gate every call here passes: the door's adjudication is not what these tests measure.
struct Admits;

impl Gate for Admits {
    fn admit(&mut self, _call: &GateCall<'_>) -> GateDecision {
        GateDecision::Admit
    }
}

fn synced(commits: u64, dirty: bool) -> keep::Synced {
    keep::Synced {
        branch: "pk/1/work".into(),
        worktree: std::path::PathBuf::from("/home/dead/wt/work"),
        from: "a".repeat(40),
        to: "b".repeat(40),
        commits,
        dirty,
    }
}

/// The commits are in the host worktree, and the answer says so with the tip a check reads.
#[test]
fn an_advanced_branch_is_answered_with_the_new_host_tip() {
    let r = call(Guest {
        said: Some(Ok(synced(3, false))),
    });
    assert_eq!(r.outcome, ToolOutcome::Ok, "{r:?}");
    assert!(r.payload.contains(&"b".repeat(12)), "{}", r.payload);
    assert!(r.payload.contains("3 commits"), "{}", r.payload);
    assert!(
        r.payload.contains("/home/dead/wt/work"),
        "the answer names the tree to check: {}",
        r.payload
    );
    assert!(
        !r.payload.contains("NOT committed"),
        "a clean tree was told it was dirty: {}",
        r.payload
    );
}

/// A dirty guest tree is said, because a check reading the host worktree will not see it.
#[test]
fn a_dirty_guest_tree_is_said_as_not_carried() {
    let r = call(Guest {
        said: Some(Ok(synced(1, true))),
    });
    assert!(r.payload.contains("NOT committed"), "{}", r.payload);
}

/// A host that already has the branch is not reported as a move.
#[test]
fn a_host_that_already_has_the_tip_says_there_is_nothing_to_carry() {
    let r = call(Guest {
        said: Some(Ok(synced(0, false))),
    });
    assert_eq!(r.outcome, ToolOutcome::Ok, "{r:?}");
    assert!(r.payload.contains("Nothing to carry"), "{}", r.payload);
}

/// The refusal is the reason, and it is a failure a session can act on.
#[test]
fn a_refusal_says_why_and_that_nothing_changed() {
    let why = "the host branch `pk/1/work` moved: aaaaaaaaaaaa is not an ancestor of bbbbbbbbbbbb";
    let r = call(Guest {
        said: Some(Err(why.to_string())),
    });
    match &r.outcome {
        ToolOutcome::Failed { reason } => assert_eq!(reason, why),
        other => panic!("a refusal answered as {other:?}"),
    }
    assert!(
        r.payload.contains("Nothing on the host was changed"),
        "{}",
        r.payload
    );
}

/// A seat whose tools already run where its work is has no door, and the answer says what it
/// asked of.
#[test]
fn a_seat_with_nothing_to_carry_is_told_so() {
    let r = call(Guest { said: None });
    assert!(matches!(r.outcome, ToolOutcome::NotRun { .. }), "{r:?}");
    assert!(
        r.payload.contains("a firecode VM holding a copy of"),
        "the answer names the substrate it asked of: {}",
        r.payload
    );
}

/// The schema the head carries: the name, the write class, and a description the lint passes.
#[test]
fn the_schema_names_the_door_and_lints_clean() {
    let s = SyncOut.schema();
    assert_eq!(s.name, "sync_out");
    assert_eq!(s.access, crate::schema::Access::Write);
    assert_eq!(crate::schema::lint_description(&s.description), vec![]);
}
