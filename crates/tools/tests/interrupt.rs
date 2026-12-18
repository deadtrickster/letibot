//! R617: every tool call is interruptible. The operator's stop reaches a running built-in tool
//! through `InvokeCtx::cancelled`, and the call answers with an interrupted result rather than
//! holding a turn nobody is waiting on any more.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use letibot_tools::ProcessHost;
use letibot_tools::backend::{
    BackendError, Command, DirEntry, ExecBackend, HostBackend, Output, tempdir::TempDir,
};
use letibot_tools::builtins::grep::Grep;
use letibot_tools::events::RecordingToolSink;
use letibot_tools::runtime::{Invocation, InvokeCtx, Registry, Tool, ToolRuntime};
use letibot_tools::schema::{Access, ToolSchema};
use letibot_transcript::{ToolCall, ToolOutcome};
use serde_json::Value;

/// A fake built-in tool that checks the cancel token in its loop, as a real walk does.
struct Slow;

impl Tool for Slow {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "slow",
            "Keep working until the operator stops the turn.",
            serde_json::json!({"type": "object", "properties": {}}),
            Access::Read,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, _args: &Value) -> Invocation {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(30) {
            if ctx.cancelled() {
                return Invocation::interrupted(
                    "the operator stopped this turn while the slow tool was working".to_string(),
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Invocation::ok("finished anyway")
    }
}

/// A tree behind a slow channel: every page of reads costs `sleep`.
struct SlowChannel {
    inner: HostBackend,
    sleep: Duration,
}

impl ExecBackend for SlowChannel {
    fn run(&self, cmd: &Command) -> Result<Output, BackendError> {
        self.inner.run(cmd)
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
        self.inner.read(path)
    }
    fn read_many(
        &self,
        paths: &[&str],
    ) -> Result<Vec<Result<Vec<u8>, BackendError>>, BackendError> {
        std::thread::sleep(self.sleep);
        Ok(paths.iter().map(|p| self.inner.read(p)).collect())
    }
    fn write(&self, path: &str, bytes: &[u8]) -> Result<(), BackendError> {
        self.inner.write(path, bytes)
    }
    fn list(&self, path: &str) -> Result<Vec<DirEntry>, BackendError> {
        self.inner.list(path)
    }
    fn list_tree(
        &self,
        root: &str,
        limit: usize,
        skip: &dyn Fn(&DirEntry) -> bool,
    ) -> Result<(Vec<DirEntry>, bool), BackendError> {
        self.inner.list_tree(root, limit, skip)
    }
    fn stat(&self, path: &str) -> Option<DirEntry> {
        self.inner.stat(path)
    }
    fn describe(&self) -> String {
        self.inner.describe()
    }
    fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
        None
    }
    fn home_path(&self) -> Option<String> {
        self.inner.home_path()
    }
    fn workspace_path(&self) -> Option<String> {
        self.inner.workspace_path()
    }
    fn root_path(&self) -> Option<String> {
        self.inner.root_path()
    }
}

fn a_stop() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// The stop lands from another thread, after `after`, as a head's Esc does while a tool runs.
fn stop_after(stop: &Arc<AtomicBool>, after: Duration) {
    let stop = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(after);
        stop.store(true, Ordering::SeqCst);
    });
}

#[test]
fn an_interrupt_ends_a_slow_built_in_tool_promptly() {
    let dir = TempDir::new();
    let stop = a_stop();
    let probe = stop.clone();
    let backend = HostBackend::writable(dir.path())
        .expect("fixture root")
        .with_interrupt_probe(move || probe.load(Ordering::SeqCst));
    let mut registry = Registry::new();
    registry.register(Box::new(Slow)).expect("registers");
    let rt = ToolRuntime::new(registry, Box::new(backend))
        .with_gate(letibot_tools::testing::allow_all());
    stop_after(&stop, Duration::from_millis(150));
    let t = Instant::now();
    let mut sink = RecordingToolSink::default();
    let call = ToolCall {
        id: "c1".into(),
        name: "slow".into(),
        arguments: "{}".into(),
    };
    let r = rt.invoke_from("t1", &call, &mut sink, Instant::now());
    let took = t.elapsed();
    assert!(
        took < Duration::from_secs(2),
        "the slow tool ran on after the stop: {took:?}"
    );
    match &r.outcome {
        ToolOutcome::Failed { reason } => assert!(
            reason.contains("interrupted"),
            "the reason does not say it was interrupted: {reason}"
        ),
        other => panic!(
            "expected an interrupted failure, got {other:?}: {}",
            r.render()
        ),
    }
}

/// 20 directories of 10 files, so a page of 64 reads is many pages of work.
fn a_large_tree(root: &Path) {
    for d in 0..20 {
        let dir = root.join(format!("d{d:02}"));
        std::fs::create_dir_all(&dir).expect("fixture dir");
        for f in 0..10 {
            std::fs::write(
                dir.join(format!("f{f:02}.rs")),
                format!("fn filler_{d}_{f}() -> u8 {{ 0 }}\n"),
            )
            .expect("fixture file");
        }
    }
}

#[test]
fn an_interrupt_ends_a_grep_over_a_large_tree_promptly() {
    let dir = TempDir::new();
    a_large_tree(dir.path());
    let stop = a_stop();
    let probe = stop.clone();
    let mut registry = Registry::new();
    registry.register(Box::new(Grep)).expect("registers");
    /// The slow channel carrying the daemon's stop flag: `interrupt_requested` is the trait's.
    struct StopAt(SlowChannel, Arc<AtomicBool>);
    impl ExecBackend for StopAt {
        fn run(&self, cmd: &Command) -> Result<Output, BackendError> {
            self.0.run(cmd)
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, BackendError> {
            self.0.read(path)
        }
        fn read_many(
            &self,
            paths: &[&str],
        ) -> Result<Vec<Result<Vec<u8>, BackendError>>, BackendError> {
            self.0.read_many(paths)
        }
        fn write(&self, path: &str, bytes: &[u8]) -> Result<(), BackendError> {
            self.0.write(path, bytes)
        }
        fn list(&self, path: &str) -> Result<Vec<DirEntry>, BackendError> {
            self.0.list(path)
        }
        fn list_tree(
            &self,
            root: &str,
            limit: usize,
            skip: &dyn Fn(&DirEntry) -> bool,
        ) -> Result<(Vec<DirEntry>, bool), BackendError> {
            self.0.list_tree(root, limit, skip)
        }
        fn stat(&self, path: &str) -> Option<DirEntry> {
            self.0.stat(path)
        }
        fn describe(&self) -> String {
            self.0.describe()
        }
        fn processes_arc(&self) -> Option<Arc<dyn ProcessHost>> {
            None
        }
        fn interrupt_requested(&self) -> bool {
            self.1.load(Ordering::SeqCst)
        }
    }
    let rt = ToolRuntime::new(
        registry,
        Box::new(StopAt(
            SlowChannel {
                inner: HostBackend::new(dir.path()).expect("fixture root"),
                sleep: Duration::from_millis(300),
            },
            probe,
        )),
    )
    .with_gate(letibot_tools::testing::allow_all());
    stop_after(&stop, Duration::from_millis(150));
    let t = Instant::now();
    let mut sink = RecordingToolSink::default();
    let call = ToolCall {
        id: "c1".into(),
        name: "grep".into(),
        arguments: r#"{"pattern":"needle_that_is_not_there"}"#.into(),
    };
    let r = rt.invoke_from("t1", &call, &mut sink, Instant::now());
    let took = t.elapsed();
    assert!(
        took < Duration::from_secs(2),
        "grep ran on after the stop: {took:?} (200 files at 300ms a page would be ~1s of work)"
    );
    match &r.outcome {
        ToolOutcome::Failed { reason } => assert!(
            reason.contains("interrupted"),
            "grep's reason does not say it was interrupted: {reason}"
        ),
        other => panic!(
            "expected an interrupted grep, got {other:?}: {}",
            r.render()
        ),
    }
}
