//! R511: a `command` monitor is run ONCE, and the friction was a model that read its exit as
//! "not yet". Three claims, each its own refusal or its own declaration:
//!
//! - a line that is already over says so, in words that name the once-only rule and print the
//!   caller's own line as the `until` loop that would wait for it;
//! - `until: true` (with `every_s`) re-runs the line until it exits 0 and fires on that exit —
//!   the shape a `ssh host 'test -f X'` watch needs;
//! - a call with two mistakes is refused ONCE, naming both.
//!
//! A table in memory stands in for the process host, so no cgroup is needed and the command
//! line itself runs on this box.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use letibot_transcript::{ToolCall, ToolOutcome};

use crate::backend::{BackendError, Command, DirEntry, ExecBackend, Output};
use crate::exec::{
    ExecError, JobId, JobView, Monitors, OutputSlice, ProcessHost, Reaping, ScopeId, ScopeKind,
    SpawnRequest, Waited,
};
use crate::runtime::{Gate, GateCall, GateDecision, Registry, ToolRuntime};

/// A process host with a monitor table and nothing else: every job question is "no such job",
/// and only `monitors`, `scope_for`, `workspace` and `command_env` answer. That is all the
/// `monitor` tool asks of it, and it keeps these tests on the command line rather than on a
/// cgroup this box has none of.
struct Table {
    monitors: Arc<Monitors>,
    scope: ScopeId,
    workspace: Option<PathBuf>,
    /// The `PATH` a watch's command is given: a directory of stubs first, so the line the
    /// report actually used - `ssh lab1x1 'test -f X'` - is the line these tests declare.
    path: Option<String>,
}

impl ProcessHost for Table {
    fn describe(&self) -> String {
        "a monitor table in memory".into()
    }
    fn command_env(&self) -> Option<Vec<(String, String)>> {
        self.path
            .as_ref()
            .map(|p| vec![("PATH".to_string(), p.clone())])
    }
    fn spawn(&self, _req: &SpawnRequest) -> Result<JobId, ExecError> {
        Err(ExecError::Spawn("a fixture starts nothing".into()))
    }
    fn arm_deadline(&self, _job: &JobId, _after: Duration) {}
    fn wait_job(&self, _job: &JobId, _deadline: Duration) -> Result<Waited, ExecError> {
        Err(ExecError::NoSuchJob("a fixture waits for nothing".into()))
    }
    fn wait_scope(&self, _scope: &ScopeId, _deadline: Duration) -> Result<Waited, ExecError> {
        Err(ExecError::NoScopes("a fixture waits for no scope".into()))
    }
    fn job(&self, _job: &JobId) -> Option<JobView> {
        None
    }
    fn jobs(&self) -> Vec<JobView> {
        Vec::new()
    }
    fn output(&self, _job: &JobId, _from: u64, _limit: usize) -> Result<OutputSlice, ExecError> {
        Err(ExecError::NoSuchJob("a fixture has no output".into()))
    }
    fn kill_job_as(&self, _job: &JobId, _by: &str) -> Result<Reaping, ExecError> {
        Err(ExecError::NoSuchJob("a fixture ends nothing".into()))
    }
    fn end_scope(&self, _scope: &ScopeId) -> Result<Reaping, ExecError> {
        Err(ExecError::NoScopes("a fixture ends no scope".into()))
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
    fn promotions(&self) -> Vec<crate::exec::Promotion> {
        Vec::new()
    }
    fn scopes(&self) -> Vec<ScopeId> {
        Vec::new()
    }
    fn reap_log(&self) -> Vec<Reaping> {
        Vec::new()
    }
    fn protected(&self) -> Vec<crate::exec::Protected> {
        Vec::new()
    }
    fn scope_for(&self, _kind: ScopeKind, _name: Option<&str>) -> Result<ScopeId, ExecError> {
        Ok(self.scope.clone())
    }
    fn monitors(&self) -> Option<&Arc<Monitors>> {
        Some(&self.monitors)
    }
    fn workspace(&self) -> Option<&std::path::Path> {
        self.workspace.as_deref()
    }
}

/// The backend: it starts nothing, reads nothing, and hands the tool the table above. No
/// `host_label`, so the command arm takes this box's fast path.
struct Fixture(Arc<Table>);

impl ExecBackend for Fixture {
    fn run(&self, _cmd: &Command) -> Result<Output, BackendError> {
        Err(BackendError::Unsupported("a fixture runs nothing"))
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
        Err(BackendError::NotFound(path.to_string()))
    }
    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), BackendError> {
        Err(BackendError::Unsupported("a fixture writes nothing"))
    }
    fn list(&self, _path: &str) -> Result<Vec<DirEntry>, BackendError> {
        Ok(Vec::new())
    }
    fn stat(&self, _path: &str) -> Option<DirEntry> {
        None
    }
    fn describe(&self) -> String {
        "a fixture over a monitor table".into()
    }
    fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
        Some(self.0.clone())
    }
    fn processes(&self) -> Option<&dyn ProcessHost> {
        Some(self.0.as_ref())
    }
}

struct Admit;

impl Gate for Admit {
    fn admit(&mut self, _: &GateCall<'_>) -> GateDecision {
        GateDecision::Admit
    }
}

/// A runtime whose `monitor` tool has a table to declare into, and the table itself. Its
/// commands are given a `PATH` whose first entry holds a stub `ssh`, so a watch on a line
/// naming another machine answers at once instead of waiting out this box's `ssh`.
fn runtime() -> (ToolRuntime, Arc<Monitors>) {
    let dir = std::env::temp_dir().join(format!(
        "r511-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    // The remote check the report used, answering "the file is not there" at once. An
    // executable the test writes itself: the seat's `edit`/`write` drop the mode to 644.
    let ssh = bin.join("ssh");
    std::fs::write(&ssh, "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let monitors = Arc::new(Monitors::new());
    let table = Arc::new(Table {
        monitors: monitors.clone(),
        // The owner's directory must exist, or the poller ends the watch before the test reads
        // it back.
        scope: ScopeId {
            kind: ScopeKind::Session,
            name: "s".into(),
            path: dir.clone(),
        },
        workspace: Some(dir),
        path: Some(path),
    });
    let mut reg = Registry::new();
    reg.register(Box::new(crate::builtins::monitor::Monitor))
        .unwrap();
    let rt = ToolRuntime::new(reg, Box::new(Fixture(table))).with_gate(Box::new(Admit));
    (rt, monitors)
}

fn declare(rt: &ToolRuntime, args: serde_json::Value) -> crate::result::ToolResult {
    rt.invoke(
        "t1",
        &ToolCall {
            id: "c1".into(),
            name: "monitor".into(),
            arguments: args.to_string(),
        },
        &mut crate::NullToolSink,
    )
}

fn failed(r: &crate::result::ToolResult) -> bool {
    matches!(r.outcome, ToolOutcome::Failed { .. })
}

/// The reported friction, as a refusal (R511): `ssh lab1x1 'test -f X'` armed as a `command`
/// watch, the model reading a non-zero exit as "not yet, keep polling until 0". The refusal has
/// to say the line runs ONCE and is not polled, and print the caller's own line rewritten as
/// the loop that would wait for it.
#[test]
fn a_command_that_is_over_says_it_runs_once_and_prints_the_loop() {
    let (rt, monitors) = runtime();
    let line = "ssh lab1x1 'test -f /tmp/r511-not-yet'";
    let r = declare(
        &rt,
        serde_json::json!({"name": "remote-file", "command": line}),
    );
    assert!(
        failed(&r),
        "a line that exited 1 was declared: {}",
        r.payload
    );
    assert!(
        r.payload.contains("runs the line ONCE"),
        "the refusal never says the line runs once: {}",
        r.payload
    );
    assert!(
        r.payload.contains("nothing polls it"),
        "the refusal never says the line is not polled: {}",
        r.payload
    );
    assert!(
        r.payload
            .contains("until ssh lab1x1 'test -f /tmp/r511-not-yet'; do sleep 20; done"),
        "the refusal does not print the caller's own line as the loop: {}",
        r.payload
    );
    assert!(
        r.payload.contains("\"until\": true"),
        "the refusal does not name the door that re-runs it: {}",
        r.payload
    );
    assert!(
        r.payload.contains("lab1x1"),
        "the refusal must keep the caller's own words: {}",
        r.payload
    );
    assert!(
        monitors.get("remote-file").is_none(),
        "it was declared anyway"
    );
}

/// A line with a `;` in it cannot be pasted into `until <line>; do …`: the loop printed for it
/// is quoted into a shell of its own, or the model pastes a syntax error.
#[test]
fn the_loop_it_prints_stays_a_loop_for_a_line_with_semicolons() {
    let (rt, _monitors) = runtime();
    let r = declare(
        &rt,
        serde_json::json!({"name": "two-words", "command": "echo oops >&2; exit 3"}),
    );
    assert!(failed(&r), "{}", r.payload);
    assert!(
        r.payload
            .contains("until sh -c 'echo oops >&2; exit 3'; do sleep 20; done"),
        "the loop printed for a line with a `;` would not run: {}",
        r.payload
    );
}

/// The half that makes the remote-file watch possible at all (R511): `until: true` re-runs the
/// line until it exits 0, and fires on that exit rather than on the first non-zero one.
#[test]
fn until_true_watches_a_condition_that_is_not_true_yet_and_fires_when_it_is() {
    let (rt, monitors) = runtime();
    let wanted = std::env::temp_dir().join(format!("r511-appears-{}", std::process::id()));
    let _ = std::fs::remove_file(&wanted);
    let r = declare(
        &rt,
        serde_json::json!({
            "name": "waits-for-file",
            "command": format!("test -f {}", wanted.display()),
            "until": true,
            "every_s": 5,
            "ttl_ms": 120_000,
        }),
    );
    assert!(
        !failed(&r),
        "`until: true` did not arm a line that is not true yet: {}",
        r.payload
    );
    let watching = monitors.get("waits-for-file").expect("the watch is live");
    assert!(
        watching.watch.describe().contains("until it does"),
        "the declaration does not say it is re-run: {}",
        watching.watch.describe()
    );
    // The file appears; the next attempt says 0 and that is the news.
    std::fs::write(&wanted, b"here").unwrap();
    let since = monitors.settled_count();
    let fired = monitors.wait_for_any(since, Duration::from_secs(40));
    let _ = std::fs::remove_file(&wanted);
    assert_eq!(fired.len(), 1, "the watch never fired: {fired:?}");
    match &fired[0].fired {
        crate::exec::monitor::Fired::Fired { why, .. } => assert!(
            why.contains("exited 0"),
            "the firing does not say the line succeeded: {why}"
        ),
        other => panic!("{other:?} is not a firing"),
    }
}

/// `until` does not make a line that cannot run watchable: 126/127 is the shell saying the
/// program is not there, and no later attempt changes that.
#[test]
fn until_still_refuses_a_line_that_cannot_run_at_all() {
    let (rt, monitors) = runtime();
    let r = declare(
        &rt,
        serde_json::json!({"name": "no-such-program", "command": "r511-no-such-program-9f3a", "until": true}),
    );
    assert!(failed(&r), "a missing program was armed: {}", r.payload);
    assert!(
        r.payload.contains("127"),
        "the refusal must carry the exit code: {}",
        r.payload
    );
    assert!(monitors.get("no-such-program").is_none());
}

/// A line that is already true at declaration is declared, and the answer says the first firing
/// is not a change — the same honesty a port watch already in its wanted state gets.
#[test]
fn until_on_a_line_that_is_already_true_says_so() {
    let (rt, _monitors) = runtime();
    let r = declare(
        &rt,
        serde_json::json!({"name": "already", "command": "true", "until": true}),
    );
    assert!(!failed(&r), "{}", r.payload);
    assert!(
        r.notes.iter().any(|n| n.contains("already exited 0")),
        "the answer does not say the condition was already true: {:?}",
        r.notes
    );
}

/// One refusal for every problem (R511): the line is already over AND the ttl is past the cap.
/// The old shape named the line alone, so the second mistake cost a whole turn to find.
#[test]
fn a_call_with_two_mistakes_names_both_in_one_refusal() {
    let (rt, monitors) = runtime();
    let r = declare(
        &rt,
        serde_json::json!({
            "name": "both",
            "command": "echo oops >&2; exit 3",
            "ttl_ms": 7_200_000u64,
        }),
    );
    assert!(failed(&r), "{}", r.payload);
    assert!(
        r.payload.contains("cap is"),
        "the ttl problem is not in the refusal: {}",
        r.payload
    );
    assert!(
        r.payload.contains("exited 3") && r.payload.contains("oops"),
        "the command problem is not in the refusal: {}",
        r.payload
    );
    assert!(monitors.get("both").is_none());
}

/// The same for an `until` watch whose interval is under the floor and whose ttl is over the cap:
/// two problems, two sentences, one turn.
#[test]
fn an_until_watch_names_the_interval_floor_and_the_cap_together() {
    let (rt, monitors) = runtime();
    let r = declare(
        &rt,
        serde_json::json!({
            "name": "fast",
            "command": "test -f /tmp/r511-nothing",
            "until": true,
            "every_s": 1,
            "ttl_ms": 7_200_000u64,
        }),
    );
    assert!(failed(&r), "{}", r.payload);
    assert!(
        r.payload.contains("shortest interval is 5s"),
        "the interval floor is not in the refusal: {}",
        r.payload
    );
    assert!(
        r.payload.contains("cap is"),
        "the cap is not in the refusal: {}",
        r.payload
    );
    assert!(monitors.get("fast").is_none());
}

/// `every_s` paces an `until` watch and nothing else: without `until` there is no interval to
/// pace, and a watch that is not a command has no line to re-run.
#[test]
fn every_s_and_until_say_nothing_to_a_watch_that_is_not_a_command() {
    let (rt, monitors) = runtime();
    let r = declare(
        &rt,
        serde_json::json!({"name": "paced", "command": "sleep 30", "every_s": 10}),
    );
    assert!(failed(&r), "`every_s` was ignored: {}", r.payload);
    assert!(
        r.payload.contains("every_s"),
        "the refusal does not name the argument: {}",
        r.payload
    );
    let r = declare(
        &rt,
        serde_json::json!({"name": "not-a-command", "path": "rel/file", "until": true}),
    );
    assert!(
        failed(&r),
        "`until` was ignored on a path watch: {}",
        r.payload
    );
    assert!(
        r.payload.contains("until"),
        "the refusal does not name the argument: {}",
        r.payload
    );
    assert!(monitors.get("paced").is_none());
    assert!(monitors.get("not-a-command").is_none());
}
