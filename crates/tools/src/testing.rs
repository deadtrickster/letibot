//! A fixture tree, a runtime over it, and a scripted retrieval backend.
//! `pub` behind the `testing` feature because the clause tests in `tests/` need the same tree the
//! unit tests use: two such trees is how they drift, and a miss is only meaningful if it is known.

/// A stub Docker engine on a unix socket: this guest has no engine, and a
/// test may never reach a real one.
pub mod docker;

use std::sync::Arc;

use letibot_transcript::ToolCall;

use crate::backend::{HostBackend, tempdir::TempDir};
use crate::builtins::retrieval::{
    Retrieval, RetrievalAnswer, RetrievalError, RetrievalKind, RetrievalQuery, Unavailable,
};
use crate::events::RecordingToolSink;
use crate::result::ToolResult;
use crate::runtime::{Registry, ToolRuntime};
use crate::spill::Spiller;

/// The tree every test in this crate reasons about. The details are chosen for the misses: a
/// plausible guess matches nothing, a doc-only symbol gives a scoped search somewhere to point,
/// and `big.txt` is large enough to spill under a small budget.
pub fn fixture_tree(root: &std::path::Path) {
    let w = |rel: &str, body: &str| {
        let p = root.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("fixture dir");
        }
        std::fs::write(p, body).expect("fixture file");
    };
    w("README.md", "letibot\na harness\n");
    w("Cargo.toml", "[package]\nname = \"fixture\"\n");
    w(
        "src/lib.rs",
        "use std::io;\n\
         pub fn parse_args(argv: &[String]) -> u8 {\n\
         \x20   let ledger = TokenLedger::new();\n\
         \x20   0\n\
         }\n",
    );
    w(
        "src/util/helper.rs",
        "pub fn help() -> &'static str { \"h\" }\n",
    );
    w(
        "docs/notes.md",
        "The server takes cache_prompt on every request.\n\
         It also takes return_tokens, which is how the ledger stays authoritative.\n",
    );
    w("tests/basic.rs", "#[test]\nfn works() {}\n");
    let big: String = (0..2_000).map(|i| format!("filler line {i}\n")).collect();
    w("big.txt", &big);
}

/// A runtime over the fixture tree, with the read-only built-ins registered.
pub struct Harness {
    pub rt: ToolRuntime,
    pub sink: RecordingToolSink,
    /// The process host, for a session built by [`runner_harness`]. Tests reach it to declare a
    /// protected pid, to end a scope, and to read the reap log: none of which is a tool call, and
    /// all of which a daemon does.
    pub processes: Option<Arc<crate::exec::HostProcesses>>,
    /// What mounting the MCP catalog did, if there was one. Empty otherwise, and
    /// an empty report is a real answer: nothing was offered and nothing was
    /// refused.
    pub mount: crate::builtins::external::mcp::MountReport,
    /// The promote channel the backend reads, for a test to simulate a head's Ctrl+B
    /// by setting it before a `bash` call runs.
    pub promote: Option<Arc<std::sync::Mutex<Option<String>>>>,
    /// The operator's stop as the backend sees it, for a test to interrupt a running `bash`.
    pub interrupt: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Held so the tree outlives the backend.
    _dir: TempDir,
    /// Held so the session's scratch directory outlives the backend, for the
    /// unconfined external harness. `None` for every other shape.
    _scratch: Option<TempDir>,
    /// Held so the box-wide notes directory outlives the `notes` tool, which
    /// reads it through its scope rather than through the backend.
    _notes_global: TempDir,
    /// The two directories the `notes` tool is scoped to, for a test that writes a fixture note
    /// or reads one back: the workspace and the box-wide notes dir.
    _notes: (std::path::PathBuf, std::path::PathBuf),
    /// The notes checkout, outside the workspace, and the project's directory in it.
    _notes_repo: TempDir,
    _notes_project: std::path::PathBuf,
    /// The file the `host_changelog` tool records into, held so the temp
    /// directory outlives the tool's scope. A test reads it directly: a test
    /// that asked the tool whether it wrote is a test of the tool's opinion.
    _changelog: std::path::PathBuf,
    /// Held so the directory `_changelog` lives in is removed with the harness.
    _changelog_dir: TempDir,
    /// The platform `host_config` runs on here: a fixture, never this box, since a test that
    /// drove the real one would change the operator's keyboard repeat or their governor.
    _host_config: Arc<FixturePlatform>,
}

impl Harness {
    /// One call, as the engine would make it.
    pub fn call(&mut self, name: &str, arguments: &str) -> ToolResult {
        let call = ToolCall {
            id: format!("call_{}", self.sink.events.len()),
            name: name.to_string(),
            arguments: arguments.to_string(),
        };
        self.rt.invoke("turn_1", &call, &mut self.sink)
    }

    /// The tree's root. Tests for the write tools have to look at the disk behind the backend: a
    /// test that asked the tool whether it wrote is a test of the tool's opinion of itself.
    pub fn root(&self) -> &std::path::Path {
        self._dir.path()
    }

    /// The session's scratch directory, for the unconfined external harness.
    /// `None` for every other shape, which has no scratch to look at.
    pub fn scratch_dir(&self) -> Option<&std::path::Path> {
        self._scratch.as_ref().map(|d| d.path())
    }

    /// The two directories the `notes` tool is scoped to, the workspace and a hermetic box-wide
    /// notes dir, owned so a test can keep using them across `call`s (which take the harness
    /// mutably).
    pub fn notes_dirs(&self) -> (std::path::PathBuf, std::path::PathBuf) {
        self._notes.clone()
    }

    /// The project's notes directory: inside the notes checkout, never inside the workspace.
    pub fn notes_project_dir(&self) -> std::path::PathBuf {
        self._notes_project.clone()
    }

    /// The notes checkout `notes_project_dir` lives in.
    pub fn notes_repo(&self) -> std::path::PathBuf {
        self._notes_repo.path().to_path_buf()
    }

    /// The host changelog this harness records into: a temp file, so a test can read what the
    /// tool wrote without going through the tool.
    pub fn changelog_file(&self) -> &std::path::Path {
        &self._changelog
    }

    /// The platform `host_config` runs on here, so a test can read what was applied, and can
    /// assert that nothing was, which is the half a refusal is about.
    pub fn host_config(&self) -> Arc<FixturePlatform> {
        Arc::clone(&self._host_config)
    }

    /// What is actually on disk, read without going through the backend.
    pub fn read_file(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root().join(rel)).unwrap_or_default()
    }

    /// Write to the tree from outside the harness: somebody else's edit.
    pub fn write_file(&self, rel: &str, body: &str) {
        let p = self.root().join(rel);
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).expect("fixture dir");
        }
        std::fs::write(p, body).expect("fixture write");
    }

    /// The modification time, for asserting that a no-op write really was one.
    pub fn mtime(&self, rel: &str) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.root().join(rel))
            .ok()
            .and_then(|m| m.modified().ok())
    }

    /// Wire the completion question, the way the daemon wires it from its own job watchers.
    /// Exposed as a method because the closure's meaning is the thing under test: a test that sets
    /// it says which jobs the harness is watching and nothing else.
    pub fn with_completion_delivered(&mut self, f: crate::runtime::CompletionDelivered) {
        self.rt.completion_delivered = Some(f);
    }
}

pub fn harness() -> Harness {
    build(Spiller::unset(), Arc::new(Unavailable), false, None)
}

pub fn harness_with_spiller(spiller: Spiller) -> Harness {
    build(spiller, Arc::new(Unavailable), false, None)
}

pub fn harness_with_retrieval(retrieval: Arc<dyn Retrieval>) -> Harness {
    build(Spiller::unset(), retrieval, false, None)
}

/// A session that can change the tree: the coder tool set, a writable backend, and an
/// adjudicator that allows. The adjudicator is explicit rather than absent, because a harness
/// whose gate happened to admit would make every write test also a test that the gate is broken.
pub fn writable_harness() -> Harness {
    writable_harness_with_gate(Some(allow_all()))
}

/// A writable session with a chosen gate. `None` attaches no adjudicator, which is the
/// fail-closed default a real daemon starts with.
pub fn writable_harness_with_gate(gate: Option<Box<dyn crate::runtime::Gate>>) -> Harness {
    build(Spiller::unset(), Arc::new(Unavailable), true, gate)
}

/// A writable session whose `notes` tool scores with the box's second tier: the duplicate
/// gate is the one caller of `similarity` that lives in a tool registry, so it is the one
/// fixture that has to hand a tier in.
pub fn writable_harness_with_tier(tier: crate::similarity::Tier) -> Harness {
    build_ext(
        Spiller::unset(),
        Arc::new(Unavailable),
        true,
        Some(allow_all()),
        None,
        false,
        Some(tier),
    )
}

/// A read-only session whose gate admits, for a tool whose own second-gate check is the thing
/// under test: with [`harness`] the first gate refuses first and the tool is never reached, and
/// with [`writable_harness`] the backend never refuses.
pub fn read_only_harness_with_gate(gate: Option<Box<dyn crate::runtime::Gate>>) -> Harness {
    build(Spiller::unset(), Arc::new(Unavailable), false, gate)
}

/// A writable session whose output is bounded. Clause 5 does not stop applying
/// because a tool can write.
pub fn writable_harness_with_budget(spiller: Spiller) -> Harness {
    build(spiller, Arc::new(Unavailable), true, Some(allow_all()))
}

/// An adjudicator that says yes to everything, for tests about tools rather than about the gate.
/// Not exported from the crate root and not something a daemon can construct by accident: it
/// lives behind the `testing` feature, and the fail-closed default is what ships.
pub fn allow_all() -> Box<dyn crate::runtime::Gate> {
    use crate::adjudicate::{AdjudicatedGate, AdjudicationDecision, AskAdjudicator};
    // The shell trust is declared here, and the declaration is the point: `ShellTrust` defaults
    // to `Unknown`, under which a bare command name is unresolved. These harnesses assert about
    // tools rather than about the shell, so they state the assumption rather than inherit a default.
    let surroundings = crate::intent::Surroundings::default().with_pinned_shell(
        "test fixture: these harnesses assert about tools, not about whether a command \
         name can be shadowed",
    );
    Box::new(
        AdjudicatedGate::new(Box::new(AskAdjudicator::new(
            "test",
            |req: &crate::adjudicate::AdjudicationRequest| {
                Some(AdjudicationDecision::selected(
                    req,
                    "allow_once",
                    "human:test",
                    "the test harness allows every gated call",
                ))
            },
        )))
        .with_surroundings(surroundings),
    )
}

/// The gate that refuses every gated call, with a workspace in its surroundings, so a refusal's
/// payload can be asserted on: the test reads what the model would read. It stands at
/// `always-ask`, so that "every gated call" includes the ones automode would admit as the
/// session's own work - an owned write is gated at this point and refused.
pub fn deny_all() -> Box<dyn crate::runtime::Gate> {
    use crate::adjudicate::{AdjudicatedGate, AdjudicationDecision, AskAdjudicator};
    let surroundings = crate::intent::Surroundings::from_env("/home/dead/Projects/letibot");
    Box::new(
        AdjudicatedGate::new(Box::new(AskAdjudicator::new(
            "test",
            |req: &crate::adjudicate::AdjudicationRequest| {
                Some(AdjudicationDecision::selected(
                    req,
                    "deny",
                    "human:test",
                    "the test harness refuses every gated call",
                ))
            },
        )))
        .with_mode(crate::mode::Mode::ALWAYS_ASK)
        .with_surroundings(surroundings),
    )
}

/// A session that can run commands, or the reason it cannot. Deliberately a `Result` and not an
/// `Option`: a test that silently skipped with no cgroup v2 would be a green test that measured
/// nothing. `gate` is explicit so a harness whose gate happened to admit cannot pass the test.
pub fn runner_harness() -> Result<Harness, crate::exec::ExecError> {
    runner_harness_with_gate(Some(allow_all()))
}

pub fn runner_harness_with_gate(
    gate: Option<Box<dyn crate::runtime::Gate>>,
) -> Result<Harness, crate::exec::ExecError> {
    runner_harness_with(gate, Default::default())
}

/// A runner whose `bash` runs under the given foreground policy.
pub fn runner_harness_foreground(
    foreground: crate::builtins::bash::ForegroundPolicy,
) -> Result<Harness, crate::exec::ExecError> {
    runner_harness_with(Some(allow_all()), foreground)
}

/// A runner that also holds `write` and `edit`, as a seat with both commands and file tools does:
/// what `bash` changed and what a later `write` is told must meet in one ledger.
pub fn writing_runner_harness() -> Result<Harness, crate::exec::ExecError> {
    runner_harness_writing(Some(allow_all()), Default::default(), true)
}

fn runner_harness_with(
    gate: Option<Box<dyn crate::runtime::Gate>>,
    foreground: crate::builtins::bash::ForegroundPolicy,
) -> Result<Harness, crate::exec::ExecError> {
    runner_harness_writing(gate, foreground, false)
}

fn runner_harness_writing(
    gate: Option<Box<dyn crate::runtime::Gate>>,
    foreground: crate::builtins::bash::ForegroundPolicy,
    writes: bool,
) -> Result<Harness, crate::exec::ExecError> {
    let dir = TempDir::new();
    fixture_tree(dir.path());
    let host = Arc::new(crate::exec::HostProcesses::new(dir.path())?);
    let promote: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let interrupt = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // A session scratch directory, because a promoted run's output has to have somewhere to go:
    // the daemon wires this from `harness::scratch_dir()`, and a fixture without it would measure
    // the no-scratch branch instead of the one that matters.
    let scratch = TempDir::new();
    let backend = crate::backend::HostBackend::executable_with(dir.path(), Arc::clone(&host))
        .expect("fixture root")
        .with_promote_channel(promote.clone())
        .with_interrupt_probe({
            let stop = interrupt.clone();
            move || stop.load(std::sync::atomic::Ordering::SeqCst)
        })
        .with_scratch_dir(scratch.path());
    let mut registry =
        crate::runner_tools_with(Arc::new(Unavailable), foreground).expect("built-ins register");
    if writes {
        registry
            .register(Box::new(crate::builtins::write::Write))
            .expect("write registers");
        registry
            .register(Box::new(crate::builtins::edit::Edit))
            .expect("edit registers");
    }
    let mut rt = ToolRuntime::new(registry, Box::new(backend));
    if let Some(g) = gate {
        rt = rt.with_gate(g);
    }
    Ok(Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: Some(host),
        mount: Default::default(),
        promote: Some(promote),
        interrupt: Some(interrupt),
        _dir: dir,
        _scratch: Some(scratch),
        _notes_global: TempDir::new(),
        _notes: (std::path::PathBuf::new(), std::path::PathBuf::new()),
        _notes_repo: TempDir::new(),
        _notes_project: std::path::PathBuf::new(),
        _changelog: std::path::PathBuf::new(),
        _changelog_dir: TempDir::new(),
        _host_config: FixturePlatform::new(),
    })
}

/// The runner's tool set over a backend that cannot start a process, for the properties `bash`
/// decides from the command text alone. It has no host, so those are measured everywhere, and a
/// call that reaches the backend gets its refusal rather than a missing cgroup.
pub fn text_only_runner_harness() -> Harness {
    let dir = TempDir::new();
    fixture_tree(dir.path());
    let backend = HostBackend::writable(dir.path()).expect("fixture root");
    let registry = crate::runner_tools(Arc::new(Unavailable)).expect("built-ins register");
    // A gate that allows, so a MODEL's call reaches the tool: the contrast the terminal
    // rule's wiring test needs is the model's entry, and a session with no adjudicator
    // would refuse it at the first gate and never reach the tool at all.
    let rt = ToolRuntime::new(registry, Box::new(backend)).with_gate(allow_all());
    Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: None,
        mount: Default::default(),
        promote: None,
        interrupt: None,
        _dir: dir,
        _scratch: None,
        _notes_global: TempDir::new(),
        _notes: (std::path::PathBuf::new(), std::path::PathBuf::new()),
        _notes_repo: TempDir::new(),
        _notes_project: std::path::PathBuf::new(),
        _changelog: std::path::PathBuf::new(),
        _changelog_dir: TempDir::new(),
        _host_config: FixturePlatform::new(),
    }
}

/// [`text_only_runner_harness`] with `bash` routing `[boundary] firecode_only` programs to `route`,
/// so a test measures where a call goes without a VM or a process host.
pub fn routed_harness(route: crate::firecode_route::FirecodeRoute) -> Harness {
    let mut h = text_only_runner_harness();
    let mut registry = crate::read_only_tools(Arc::new(Unavailable)).expect("built-ins register");
    registry
        .register(Box::new(
            crate::builtins::bash::Bash::default().with_firecode_route(Some(route)),
        ))
        .expect("bash registers");
    let backend = HostBackend::writable(h.root()).expect("fixture root");
    h.rt = ToolRuntime::new(registry, Box::new(backend)).with_gate(allow_all());
    h
}

/// A session that can run commands inside a measured project-scoped boundary, or the reason it
/// cannot. A `Result` for [`runner_harness`]'s reason, and here the error branch is the more
/// interesting: a host with no usable user namespace is a real host, so the caller must say.
pub fn confined_harness() -> Result<Harness, crate::exec::ExecError> {
    confined_harness_with(|root| crate::exec::Bwrap::project(root).map(|b| Box::new(b) as _))
}

/// The same, over a chosen confinement, so a test can build a boundary that is
/// deliberately broken and check what the substrate does about it.
pub fn confined_harness_with(
    build: impl FnOnce(
        &std::path::Path,
    ) -> Result<Box<dyn crate::exec::Confinement>, crate::exec::ExecError>,
) -> Result<Harness, crate::exec::ExecError> {
    confined_harness_with_gate(None, build)
}

/// A confined session whose spill, `/tmp`, build dirs and children's spills are placed and put in
/// its view the way the daemon's open does, over `[gc] root = gc_root` on box `box`.
pub fn confined_owner_harness(
    gate: Box<dyn crate::runtime::Gate>,
    gc_root: &std::path::Path,
    owner: &str,
) -> Result<Harness, crate::exec::ExecError> {
    let places = crate::lifecycle::Places {
        gc_root: gc_root.to_path_buf(),
        box_id: "box".into(),
        settings: crate::lifecycle::Settings {
            root: Some(gc_root.to_path_buf()),
            ..Default::default()
        },
        data_dir: gc_root.join("data"),
        rundir: gc_root.join("run"),
        daemon_logs: gc_root.join("logs"),
        firecode_runs: None,
        firecode_cache: None,
        proc_root: "/proc".into(),
        cgroup_fs: "/sys/fs/cgroup".into(),
        docker_engine: None,
    };
    let (spill, tmp) = crate::lifecycle::session_dirs(&places, owner)
        .map_err(|e| crate::exec::ExecError::NoConfinement(e.to_string()))?;
    let dir = TempDir::new();
    fixture_tree(dir.path());
    let root = dir
        .path()
        .canonicalize()
        .unwrap_or_else(|_| dir.path().to_path_buf());
    let confine = crate::exec::Bwrap::project(&root).map(|b| Box::new(b) as _)?;
    let host = Arc::new(crate::exec::HostProcesses::confined(&root, confine)?);
    let backend = crate::backend::HostBackend::executable_with(&root, Arc::clone(&host))
        .expect("fixture root")
        .with_scratch_dir(&spill)
        .with_own_view(
            &tmp,
            crate::lifecycle::own_view(&places, owner, &spill, &tmp),
        )
        .map_err(|e| crate::exec::ExecError::NoConfinement(e.to_string()))?;
    let registry = crate::runner_tools(Arc::new(Unavailable)).expect("built-ins register");
    let rt = ToolRuntime::new(registry, Box::new(backend)).with_gate(gate);
    Ok(Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: Some(host),
        mount: Default::default(),
        promote: None,
        interrupt: None,
        _dir: dir,
        _scratch: None,
        _notes_global: TempDir::new(),
        _notes: (std::path::PathBuf::new(), std::path::PathBuf::new()),
        _notes_repo: TempDir::new(),
        _notes_project: std::path::PathBuf::new(),
        _changelog: std::path::PathBuf::new(),
        _changelog_dir: TempDir::new(),
        _host_config: FixturePlatform::new(),
    })
}

/// A confined session with a chosen gate, the confined half of [`runner_harness_with_gate`]: a
/// harness whose gate happened to admit would make every boundary test also a test that the gate
/// is broken, and a test that counts the gate's calls needs one it chose.
pub fn confined_harness_with_gate(
    gate: Option<Box<dyn crate::runtime::Gate>>,
    build: impl FnOnce(
        &std::path::Path,
    ) -> Result<Box<dyn crate::exec::Confinement>, crate::exec::ExecError>,
) -> Result<Harness, crate::exec::ExecError> {
    let dir = TempDir::new();
    fixture_tree(dir.path());
    // Canonicalised, because the backend canonicalises its root and the view is
    // compared lexically. A `/tmp` that is a symlink would otherwise put the
    // project outside its own view.
    let root = dir
        .path()
        .canonicalize()
        .unwrap_or_else(|_| dir.path().to_path_buf());
    let confine = build(&root)?;
    let host = Arc::new(crate::exec::HostProcesses::confined(&root, confine)?);
    let backend = crate::backend::HostBackend::executable_with(&root, Arc::clone(&host))
        .expect("fixture root");
    let registry = crate::runner_tools(Arc::new(Unavailable)).expect("built-ins register");
    let mut rt = ToolRuntime::new(registry, Box::new(backend));
    if let Some(g) = gate {
        rt = rt.with_gate(g);
    } else {
        rt = rt.with_gate(allow_all());
    }
    Ok(Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: Some(host),
        mount: Default::default(),
        promote: None,
        interrupt: None,
        _dir: dir,
        _scratch: None,
        _notes_global: TempDir::new(),
        _notes: (std::path::PathBuf::new(), std::path::PathBuf::new()),
        _notes_repo: TempDir::new(),
        _notes_project: std::path::PathBuf::new(),
        _changelog: std::path::PathBuf::new(),
        _changelog_dir: TempDir::new(),
        _host_config: FixturePlatform::new(),
    })
}

/// A session whose commands really RUN (a plain process-group tree, which needs no cgroup) while
/// the view the runtime reasons about is one a real boundary measured. On a box whose `bwrap`
/// cannot make a namespace there is no measured boundary to test against, and what such a test can
/// still measure is everything the runtime decides ABOUT the view: which places a command could
/// write, what a grant does to it, and which of a call's findings become a card. `wrap` returns no
/// argv, so the boundary is described and not enforced - and a test over it must not read its
/// success as proof that the boundary holds.
pub fn carrying_view_harness(
    gate: Box<dyn crate::runtime::Gate>,
    view: impl FnOnce(&std::path::Path) -> crate::exec::confine::ViewSpec,
) -> Harness {
    let dir = TempDir::new();
    let temp = dir
        .path()
        .canonicalize()
        .unwrap_or_else(|_| dir.path().to_path_buf());
    // The project is a directory of its own under the fixture, so a test has somewhere beside it
    // that the view does NOT hold - which is where a container's own writes land.
    let root = temp.join("project");
    fixture_tree(&root);
    let view = view(&root);
    let tree: Box<dyn crate::exec::ScopeTree> = Box::new(PlainScopes::over(temp.join("scopes")));
    let host = Arc::new(
        crate::exec::HostProcesses::with_tree(&root, tree)
            .with_confinement(Box::new(CarriedView::new(view))),
    );
    let backend = crate::backend::HostBackend::executable_with(&root, Arc::clone(&host))
        .expect("fixture root");
    let registry = crate::runner_tools(Arc::new(Unavailable)).expect("built-ins register");
    let rt = ToolRuntime::new(registry, Box::new(backend)).with_gate(gate);
    Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: Some(host),
        mount: Default::default(),
        promote: None,
        interrupt: None,
        _dir: dir,
        _scratch: None,
        _notes_global: TempDir::new(),
        _notes: (std::path::PathBuf::new(), std::path::PathBuf::new()),
        _notes_repo: TempDir::new(),
        _notes_project: std::path::PathBuf::new(),
        _changelog: std::path::PathBuf::new(),
        _changelog_dir: TempDir::new(),
        _host_config: FixturePlatform::new(),
    }
}

/// The carried view [`carrying_view_harness`] hands its host: a boundary record, and no argv.
struct CarriedView {
    boundary: crate::exec::Boundary,
}

impl CarriedView {
    fn new(view: crate::exec::confine::ViewSpec) -> CarriedView {
        CarriedView {
            boundary: crate::exec::Boundary::namespaces(
                "a carried view: described, not enforced",
                view,
                crate::exec::confine::Egress::Denied,
                Default::default(),
                Default::default(),
            ),
        }
    }
}

impl crate::exec::Confinement for CarriedView {
    fn describe(&self) -> String {
        "a CARRIED view: every decision is made about it, and no namespace enforces it".into()
    }

    fn boundary(&self) -> Option<&crate::exec::Boundary> {
        Some(&self.boundary)
    }

    fn wrap(
        &self,
        _plan: &crate::exec::ConfinePlan<'_>,
    ) -> Result<Vec<String>, crate::exec::ExecError> {
        Ok(Vec::new())
    }
}

/// A scope tree that is directories and a `cgroup.procs` a test writes into: what a kernel would
/// answer, on a box with no cgroup v2 subtree to delegate. A command started under it really runs;
/// what it does not get is a kernel's reaping, so a test over it ends its own processes.
struct PlainScopes {
    root: std::path::PathBuf,
}

impl PlainScopes {
    fn over(root: std::path::PathBuf) -> PlainScopes {
        let _ = std::fs::create_dir_all(&root);
        PlainScopes { root }
    }
}

impl crate::exec::ScopeTree for PlainScopes {
    fn describe(&self) -> String {
        format!("plain directories under {}", self.root.display())
    }

    fn root(&self) -> Option<std::path::PathBuf> {
        Some(self.root.clone())
    }

    fn open(
        &self,
        kind: crate::exec::ScopeKind,
        name: &str,
        parent: Option<&crate::exec::ScopeId>,
    ) -> Result<crate::exec::ScopeId, crate::exec::ExecError> {
        use crate::exec::ExecError;
        let base = parent
            .map(|p| p.path.clone())
            .unwrap_or_else(|| self.root.clone());
        let path = base.join(format!("{}.{name}", kind.as_str()));
        std::fs::create_dir_all(&path)
            .map_err(|e| ExecError::Spawn(format!("{}: {e}", path.display())))?;
        for file in ["cgroup.procs", "pids.current"] {
            std::fs::write(path.join(file), b"")
                .map_err(|e| ExecError::Spawn(format!("{}: {e}", path.display())))?;
        }
        Ok(crate::exec::ScopeId {
            kind,
            name: name.to_string(),
            path,
        })
    }

    /// What the kernel would answer: the pids the join script wrote, less the ones that have gone.
    fn members(&self, scope: &crate::exec::ScopeId) -> Result<Vec<u32>, crate::exec::ExecError> {
        use crate::exec::ExecError;
        let body = std::fs::read_to_string(scope.path.join("cgroup.procs"))
            .map_err(|e| ExecError::NoSuchScope(format!("{}: {e}", scope.path.display())))?;
        Ok(body
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .filter(|pid| crate::exec::procs::read(*pid).is_some())
            .collect())
    }

    /// Nothing is signalled here, on purpose: a fixture that killed a process would kill the test
    /// that started it. A test stands its own pid in for whatever a command left behind.
    fn end(&self, scope: &crate::exec::ScopeId) -> crate::exec::Reaping {
        use crate::exec::Reaped;
        let observed = self
            .members(scope)
            .unwrap_or_default()
            .into_iter()
            .map(Reaped::observe)
            .collect();
        let removed = std::fs::remove_dir_all(&scope.path).is_ok();
        crate::exec::Reaping {
            scope: scope.clone(),
            at: std::time::SystemTime::now(),
            mechanism: "nothing to kill",
            observed,
            survivors: Vec::new(),
            waited: std::time::Duration::ZERO,
            removed,
            note: None,
        }
    }

    fn migrate(
        &self,
        _from: &crate::exec::ScopeId,
        _to: &crate::exec::ScopeId,
    ) -> Result<crate::exec::Migration, crate::exec::ExecError> {
        Err(crate::exec::ExecError::Spawn(
            "this tree cannot move a process".into(),
        ))
    }

    fn list(&self) -> Vec<crate::exec::ScopeId> {
        Vec::new()
    }
}

/// A session with the network tools registered, over whatever is behind them. The gate allows,
/// because what these tests are about is the second gate: the backend seam. A session with no
/// adjudicator refuses at the first gate and never reaches the tool.
pub fn external_harness(backends: crate::ExternalBackends) -> Harness {
    external_harness_with_gate(backends, Some(allow_all()))
}

pub fn external_harness_with_gate(
    backends: crate::ExternalBackends,
    gate: Option<Box<dyn crate::runtime::Gate>>,
) -> Harness {
    build_ext(
        Spiller::unset(),
        Arc::new(Unavailable),
        false,
        gate,
        Some(backends),
        false,
        None,
    )
}

/// A writable, unconfined session with the network tools registered, over whatever is behind
/// them. The read-only [`external_harness`] cannot exercise the `web_fetch` scratchpad, so this
/// one roots the backend at `/` with the fixture tree as cwd, the leticode seat's shape.
pub fn writable_external_harness(backends: crate::ExternalBackends) -> Harness {
    build_ext(
        Spiller::unset(),
        Arc::new(Unavailable),
        true,
        Some(allow_all()),
        Some(backends),
        true,
        None,
    )
}

/// A session over a chosen backend with the coder tool set and an allowing gate. `notes` is scoped
/// to `(workspace, global)` on purpose: a scope that disagrees with the backend is what a placed
/// session's daemon-side scope looks like.
pub fn harness_over(
    backend: Box<dyn crate::backend::ExecBackend>,
    workspace: std::path::PathBuf,
    global: std::path::PathBuf,
) -> Harness {
    let mut registry = crate::coder_tools(Arc::new(Unavailable)).expect("built-ins register");
    let notes_repo = TempDir::new();
    let notes_project = notes_repo.path().join("proj");
    let scope: Arc<dyn crate::builtins::notes::NotesScope> = Arc::new(TestNotesScope {
        workspace: workspace.clone(),
        global: global.clone(),
        repo: notes_repo.path().to_path_buf(),
        project: notes_project.clone(),
    });
    registry
        .register(Box::new(crate::builtins::notes::NotesTool::new(scope)))
        .expect("notes registers");
    let rt = ToolRuntime::new(registry, backend).with_gate(allow_all());
    Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: None,
        mount: Default::default(),
        promote: None,
        interrupt: None,
        _dir: TempDir::new(),
        _scratch: None,
        _notes_global: TempDir::new(),
        _notes: (workspace, global),
        _notes_repo: notes_repo,
        _notes_project: notes_project,
        _changelog: std::path::PathBuf::new(),
        _changelog_dir: TempDir::new(),
        _host_config: FixturePlatform::new(),
    }
}

fn build(
    spiller: Spiller,
    retrieval: Arc<dyn Retrieval>,
    writable: bool,
    gate: Option<Box<dyn crate::runtime::Gate>>,
) -> Harness {
    build_ext(spiller, retrieval, writable, gate, None, false, None)
}

fn build_ext(
    spiller: Spiller,
    retrieval: Arc<dyn Retrieval>,
    writable: bool,
    gate: Option<Box<dyn crate::runtime::Gate>>,
    external: Option<crate::ExternalBackends>,
    unconfined: bool,
    notes_tier: Option<crate::similarity::Tier>,
) -> Harness {
    let dir = TempDir::new();
    fixture_tree(dir.path());
    // `unconfined` roots the backend at `/` with the fixture tree as cwd, the way the leticode
    // seat does: relative paths still start in the tree, but an absolute path is reachable. The
    // scratch is a per-session temp dir, set on the backend the way the daemon does.
    let scratch = if unconfined {
        Some(TempDir::new())
    } else {
        None
    };
    let (backend, registry): (HostBackend, Registry) = if writable && unconfined {
        (
            HostBackend::writable("/")
                .expect("root")
                .with_cwd(dir.path())
                .expect("fixture cwd")
                .with_scratch_dir(scratch.as_ref().unwrap().path()),
            crate::coder_tools(retrieval).expect("built-ins register"),
        )
    } else if writable {
        (
            HostBackend::writable(dir.path()).expect("fixture root"),
            crate::coder_tools(retrieval).expect("built-ins register"),
        )
    } else {
        (
            HostBackend::new(dir.path()).expect("fixture root"),
            crate::read_only_tools(retrieval).expect("built-ins register"),
        )
    };
    // The host changelog, over a scope of this fixture's own: a temp file per harness, so a test
    // never records into this box's real config dir. Registered before `with_session_tools`, which
    // puts a `nowhere` one behind any registry that has none, and the scoped one can record.
    let changelog_dir = TempDir::new();
    let changelog_file = changelog_dir.path().join(crate::builtins::changelog::FILE);
    let changelog_scope: Arc<dyn crate::builtins::changelog::ChangelogScope> =
        Arc::new(TestChangelogScope {
            file: changelog_file.clone(),
            who: "s-fixture".to_string(),
        });
    let mut registry = registry;
    registry
        .register(Box::new(
            crate::builtins::changelog::HostChangelogTool::new(changelog_scope),
        ))
        .expect("the host changelog registers");
    // The host config's platform is a FIXTURE, and its privilege is a fixed refusal: a test that
    // drove this box's real `defaults`/`xset` would change the operator's keyboard repeat, and one
    // that detected privilege would answer differently on a root box than on theirs.
    let host_config = FixturePlatform::new();
    registry
        .register(Box::new(
            crate::builtins::host_config::HostConfigTool::new(std::sync::Arc::new(
                TestChangelogScope {
                    file: changelog_file.clone(),
                    who: "s-fixture".to_string(),
                },
            ))
            .with_platform(
                Arc::clone(&host_config) as Arc<dyn crate::builtins::host_config::Platform>
            )
            .with_privilege(crate::builtins::host_config::Privilege::None(
                "the fixture has no askpass, and this is the sentence a person would read".into(),
            )),
        ))
        .expect("the host config registers");
    // The session tool rides every registry, exactly as the real harness seats it: the read-only
    // roles name `todo_write`, so a registry they resolve against has to include it. An empty
    // board, since these tests are not about the todo pane.
    let mut registry = crate::with_session_tools(
        registry,
        Arc::new(crate::builtins::todo::TodoBoard::new(Vec::new())),
        None,
        None,
        None,
        Arc::new(crate::builtins::task::NoTaskRunner),
        Arc::new(crate::builtins::skill::SkillRegistry::default()),
        crate::builtins::skill::Seat::new(),
        Arc::new(crate::builtins::lsp::LspConfig::default()),
        crate::builtins::task::TaskReach::anywhere(),
        true, // `[tools] todo_write_partial`, the default a fixture keeps
    )
    .expect("todo_write registers");
    // And the notes tool, over a scope of this fixture's own: a temp dir per harness, so a test
    // never reads this box's real config. Registered in the read-only shape too, because the
    // tool's read verbs must refuse honestly there rather than vanish.
    let notes_global = TempDir::new();
    let notes_repo = TempDir::new();
    let notes_project = notes_repo.path().join("proj");
    let notes_scope: Arc<dyn crate::builtins::notes::NotesScope> = Arc::new(TestNotesScope {
        workspace: dir.path().to_path_buf(),
        global: notes_global.path().to_path_buf(),
        repo: notes_repo.path().to_path_buf(),
        project: notes_project.clone(),
    });
    let notes_dirs = (dir.path().to_path_buf(), notes_global.path().to_path_buf());
    registry
        .register(Box::new(
            crate::builtins::notes::NotesTool::new(notes_scope).with_tier(notes_tier),
        ))
        .expect("notes registers");
    // Registered, not seated: a role is what a session's prompt carries, and these three plus the
    // read-only seven are over the seat ceiling.
    let (registry, mount) = match &external {
        Some(b) => {
            let mut reg = crate::external_tools(registry, b).expect("external tools register");
            // A real session mounts at open, against the role's remaining seats.
            let report = crate::builtins::external::mcp::mount(
                &mut reg,
                b.mcp.clone(),
                crate::DEFAULT_MAX_TOOLS,
            );
            (reg, report)
        }
        None => (registry, Default::default()),
    };
    let mut rt = ToolRuntime::new(registry, Box::new(backend)).with_spiller(spiller);
    if let Some(g) = gate {
        rt = rt.with_gate(g);
    }
    Harness {
        rt,
        sink: RecordingToolSink::new(),
        processes: None,
        mount,
        promote: None,
        interrupt: None,
        _dir: dir,
        _scratch: scratch,
        _notes_global: notes_global,
        _notes: notes_dirs,
        _notes_repo: notes_repo,
        _notes_project: notes_project,
        _changelog: changelog_file,
        _changelog_dir: changelog_dir,
        _host_config: host_config,
    }
}

/// The `notes` tool's scope for a fixture: the fixture tree as the workspace
/// and a per-harness temp dir as the box-wide notes, so a test that lists or
/// reads never depends on (or writes to) this box's real config directory.
struct TestNotesScope {
    workspace: std::path::PathBuf,
    global: std::path::PathBuf,
    repo: std::path::PathBuf,
    project: std::path::PathBuf,
}
/// The `host_changelog` tool's scope for a fixture: one temp file and a chosen writer, so a test
/// records without ever touching this box's real config dir.
struct TestChangelogScope {
    file: std::path::PathBuf,
    who: String,
}

impl crate::builtins::changelog::ChangelogScope for TestChangelogScope {
    fn path(&self) -> std::path::PathBuf {
        self.file.clone()
    }

    fn host(&self) -> String {
        "fixture-box".to_string()
    }

    fn who(&self) -> String {
        self.who.clone()
    }
}

/// The platform a fixture's `host_config` runs on: two settings, one that needs root and one that
/// does not, and every apply recorded. A fixture rather than the real arm because the tool's whole
/// point is that it changes the machine, and `applied` is what a refusal is measured against.
pub struct FixturePlatform {
    knob: std::sync::Mutex<String>,
    rooted: std::sync::Mutex<String>,
    applied: std::sync::Mutex<Vec<String>>,
}

/// The fixture's settings, in the shape a platform's are.
const FIXTURE_SETTINGS: &[crate::builtins::host_config::Setting] = &[
    crate::builtins::host_config::Setting {
        name: "fixture-knob",
        unit: "a word",
        needs_root: false,
        note: "read from the fixture, written by the fixture",
    },
    crate::builtins::host_config::Setting {
        name: "fixture-root-knob",
        unit: "a word",
        needs_root: true,
        note: "read from the fixture, written with `sudo` — so a fixture without privilege refuses",
    },
];

impl FixturePlatform {
    /// A platform whose two settings read `before` and `root-before`.
    pub fn new() -> Arc<FixturePlatform> {
        Arc::new(FixturePlatform {
            knob: std::sync::Mutex::new("before".to_string()),
            rooted: std::sync::Mutex::new("root-before".to_string()),
            applied: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// What `fixture-knob` is now.
    pub fn knob(&self) -> String {
        self.knob.lock().expect("the fixture's knob").clone()
    }

    /// Every command the tool has run here, in order; empty after a refusal.
    pub fn applied(&self) -> Vec<String> {
        self.applied.lock().expect("the fixture's log").clone()
    }

    fn setting(name: &str) -> Option<&'static crate::builtins::host_config::Setting> {
        FIXTURE_SETTINGS.iter().find(|s| s.name == name)
    }

    fn cell(&self, name: &str) -> Option<&std::sync::Mutex<String>> {
        match name {
            "fixture-knob" => Some(&self.knob),
            "fixture-root-knob" => Some(&self.rooted),
            _ => None,
        }
    }
}

impl crate::builtins::host_config::Platform for FixturePlatform {
    fn name(&self) -> &'static str {
        "fixture"
    }

    fn settings(&self) -> &'static [crate::builtins::host_config::Setting] {
        FIXTURE_SETTINGS
    }

    fn read(
        &self,
        setting: &str,
    ) -> Result<crate::builtins::host_config::Reading, crate::builtins::host_config::Refusal> {
        match self.cell(setting) {
            Some(cell) => Ok(crate::builtins::host_config::Reading {
                value: cell.lock().expect("the fixture's value").clone(),
                how: "the fixture".to_string(),
                note: String::new(),
            }),
            None => Err(crate::builtins::host_config::Refusal::new(
                format!("the fixture has no `{setting}`"),
                "The fixture's settings are `fixture-knob` and `fixture-root-knob`. Nothing was \
                 changed.",
            )),
        }
    }

    fn check(
        &self,
        setting: &str,
        value: &str,
    ) -> Result<(), crate::builtins::host_config::Refusal> {
        match Self::setting(setting) {
            // The fixture takes one word, which is all its settings are.
            Some(_) if !value.trim().is_empty() => Ok(()),
            Some(_) => Err(crate::builtins::host_config::Refusal::new(
                format!("`{setting}` takes a word, and this is empty"),
                "Nothing was changed.",
            )),
            None => Err(crate::builtins::host_config::Refusal::new(
                format!("the fixture has no `{setting}`"),
                "The fixture's settings are `fixture-knob` and `fixture-root-knob`. Nothing was \
                 changed.",
            )),
        }
    }

    fn apply(
        &self,
        setting: &str,
        value: &str,
        privilege: &crate::builtins::host_config::Privilege,
    ) -> Result<crate::builtins::host_config::Applied, crate::builtins::host_config::Refusal> {
        self.check(setting, value)?;
        let Some(s) = Self::setting(setting) else {
            return Err(crate::builtins::host_config::Refusal::new(
                format!("the fixture has no `{setting}`"),
                "Nothing was changed.",
            ));
        };
        let command = if s.needs_root {
            let (argv, _) = privilege
                .as_root(&[format!("fixture-write {value}")])
                .map_err(|r| {
                    crate::builtins::host_config::Refusal::new(
                        format!("{} (the fixture's own sentence)", r.what),
                        r.why,
                    )
                })?;
            argv.join(" ")
        } else {
            format!("fixture-write {value}")
        };
        self.applied
            .lock()
            .expect("the fixture's log")
            .push(command.clone());
        if let Some(cell) = self.cell(setting) {
            *cell.lock().expect("the fixture's value") = value.to_string();
        }
        Ok(crate::builtins::host_config::Applied { ran: vec![command] })
    }
}

impl crate::builtins::notes::NotesScope for TestNotesScope {
    fn workspace(&self) -> std::path::PathBuf {
        self.workspace.clone()
    }
    fn global_dir(&self) -> std::path::PathBuf {
        self.global.clone()
    }
    fn project_dir(&self) -> std::path::PathBuf {
        self.project.clone()
    }
    fn repo(&self) -> Option<std::path::PathBuf> {
        Some(self.repo.clone())
    }
}

/// A retrieval backend that answers from a script. The four scripts are the four cases the seam
/// distinguishes, and they are the reason it is a trait: none of them needs a corpus, an embedder
/// or a network.
pub struct Scripted {
    answer: Result<RetrievalAnswer, &'static str>,
}

impl Scripted {
    pub fn answering() -> Arc<dyn Retrieval> {
        Arc::new(Scripted {
            answer: Ok(RetrievalAnswer {
                text: "The ledger is append-only.".into(),
                citations: vec!["docs/notes.md:2".into()],
                covered: true,
                rewritten_query: None,
            }),
        })
    }

    /// The corpus says it does not cover the question.
    pub fn no_coverage() -> Arc<dyn Retrieval> {
        Arc::new(Scripted {
            answer: Ok(RetrievalAnswer {
                text: String::new(),
                citations: vec![],
                covered: false,
                rewritten_query: None,
            }),
        })
    }

    /// Text with nothing behind it: the footnote-less hallucination.
    pub fn uncited() -> Arc<dyn Retrieval> {
        Arc::new(Scripted {
            answer: Ok(RetrievalAnswer {
                text: "Probably in the ledger module.".into(),
                citations: vec![],
                covered: true,
                rewritten_query: None,
            }),
        })
    }

    /// A backend that searched for something else.
    pub fn rewriting() -> Arc<dyn Retrieval> {
        Arc::new(Scripted {
            answer: Ok(RetrievalAnswer {
                text: "Spilling writes the full output to a store.".into(),
                citations: vec!["docs/notes.md:1".into()],
                covered: true,
                rewritten_query: Some("output retention policy".into()),
            }),
        })
    }

    pub fn broken() -> Arc<dyn Retrieval> {
        Arc::new(Scripted {
            answer: Err("connection refused"),
        })
    }
}

impl Retrieval for Scripted {
    fn ask(
        &self,
        _kind: RetrievalKind,
        _query: &RetrievalQuery,
    ) -> Result<RetrievalAnswer, RetrievalError> {
        match &self.answer {
            Ok(a) => Ok(a.clone()),
            Err(e) => Err(RetrievalError::Transport((*e).to_string())),
        }
    }

    fn describe(&self) -> String {
        "scripted".into()
    }
}

/// A fixture's `git` with none of this box's configuration. The one spelling lives in
/// `letibot-testenv`, which every crate's tests already reach; this is the name the fixture code
/// here and in `tests/` of the crates above was written against.
/// Covers commands a TEST runs; code under test inherits the daemon's env, see [`repo_config`].
pub fn git(dir: &std::path::Path) -> std::process::Command {
    letibot_testenv::git_in(dir)
}

/// The identity and signing policy a fixture repository states in its own config. Needed on top of
/// [`git`] because code under test inherits the daemon's environment, and a global
/// `commit.gpgsign` would fail every landing rebase.
pub fn repo_config(repo: &std::path::Path) {
    letibot_testenv::repo_config(repo)
}

/// A session id no other fixture holds, in this process or another. Its last eight characters are
/// `01abcdef`, the short id a suite keeps as `SHORT` and asserts on in owner-home paths and branch
/// names, so a fixture that spells those does not change.
///
/// A fixture that places on the box it runs on (the fake `ssh` is a local script) must not share
/// one id with another fixture: `lifecycle::remote::live_check` reads every `/proc/*/environ` for
/// the session's mark before a sweep, so a shared id reads another fixture's still-running marked
/// command - a sibling test in the same binary, or another run of the same suite - as a process of
/// this session, and the close refuses to free anything. That is a red `nothing was freed on
/// <host>: a process of this session (pid N) still runs there` with the pid belonging to nobody
/// who is being asked about.
pub fn session_id() -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "s-{}x{}x01abcdef",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// How long a test waits for a thing to happen before it calls it never-happened. Generous on
/// purpose: nothing here asserts how FAST anything is, and a loaded box is slow.
pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// The gap between two looks inside a busy wait: short enough that an event which has already
/// been handled is not blurred by the wait, long enough that the wait costs the box nothing.
const TICK: std::time::Duration = std::time::Duration::from_millis(2);

/// Poll `cond` until it holds, and panic naming `what` if it has not within [`PATIENCE`]. A busy
/// wait, not a sleep: it ends when the thing happened instead of after a guess about how long
/// that takes.
pub fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    wait_for(what, || cond().then_some(()));
}

/// The same for a wait that answers something: `Some` ends it and is returned, `None` keeps
/// looking. A pid stamp, a row or a socket is handed back rather than looked at twice.
pub fn wait_for<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + PATIENCE;
    loop {
        if let Some(got) = look() {
            return got;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "waited {PATIENCE:?} for {what}, which never happened"
        );
        std::thread::sleep(TICK);
    }
}

/// Poll `cond` for a bound of its own and answer whether it happened, for the waits that are not
/// [`PATIENCE`]-long and for the ones a caller reports as a count rather than a panic.
pub fn wait_within(limit: std::time::Duration, cond: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + limit;
    let mut cond = cond;
    while std::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(TICK);
    }
    cond()
}

/// A backend that answers [`ExecBackend::host_label`] with a host name: a session placed on
/// another machine. Nothing runs and no file is read - every operation refuses - so a
/// tool that reaches for this machine instead of the placement says so by running it, and the
/// refusal it owes is the only answer it can get.
pub struct PlacedHost {
    /// The name [`ExecBackend::host_label`] answers, as `SshBackend` spells one.
    pub host: String,
}

impl crate::backend::ExecBackend for PlacedHost {
    fn run(
        &self,
        _cmd: &crate::backend::Command,
    ) -> Result<crate::backend::Output, crate::backend::BackendError> {
        Err(crate::backend::BackendError::Unsupported(
            "a placed-host fake runs nothing",
        ))
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, crate::backend::BackendError> {
        Err(crate::backend::BackendError::NotFound(path.to_string()))
    }
    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), crate::backend::BackendError> {
        Err(crate::backend::BackendError::Unsupported(
            "a placed-host fake writes nothing",
        ))
    }
    fn list(
        &self,
        _path: &str,
    ) -> Result<Vec<crate::backend::DirEntry>, crate::backend::BackendError> {
        Ok(Vec::new())
    }
    fn stat(&self, _path: &str) -> Option<crate::backend::DirEntry> {
        None
    }
    fn describe(&self) -> String {
        format!("{} over ssh", self.host)
    }
    fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
        None
    }
    fn host_label(&self) -> Option<String> {
        Some(self.host.clone())
    }
}

/// A placed machine that ANSWERS: a canned `ps` table and the pids `kill` succeeds on.
/// Both doors a placed session's process tools go through - the backend's `run` and the
/// monitor poller's [`crate::exec::ProcessHost::probe`] - dispatch into the same table, so a
/// test says once what the machine's processes are and every tool answers from there. A
/// successful `kill` removes the row, as a real machine's table does once the process is dead.
pub struct PlacedMachine {
    /// The machine's process table, in the columns `ps -eo user=,pid=,ppid=,state=,etimes=,pcpu=,rss=,args=`
    /// prints: `user pid ppid state etimes pcpu rss args…`. The user column is the machine's
    /// own filter, and every canned row answers to it.
    pub table: std::sync::Mutex<Vec<String>>,
    /// The pids `kill` succeeds on. Every other pid is answered "No such process", as a real
    /// machine answers a pid that is not there.
    pub killable: std::sync::Mutex<Vec<u32>>,
    /// Every signal the machine received, (pid, signal number), in order - what a test reads
    /// back to say the signal went to the machine and not to this box.
    pub kills: std::sync::Mutex<Vec<(u32, i32)>>,
}

impl PlacedMachine {
    pub fn new(rows: &[&str], killable: &[u32]) -> Self {
        PlacedMachine {
            table: std::sync::Mutex::new(rows.iter().map(|s| s.to_string()).collect()),
            killable: std::sync::Mutex::new(killable.to_vec()),
            kills: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// One command's answer, as the machine would give it: (stdout, exit). The commands are
    /// the ones [`crate::exec::placed`] sends - `sh -c` for the table, `ps -p … -o …`,
    /// `kill -N pid` - and a command that is none of those gets a shell's 127, so a test whose
    /// tool started sending something else fails loudly instead of quietly.
    pub fn step(&self, argv: &[String]) -> (String, i32) {
        match argv.first().map(|s| s.as_str()) {
            Some("kill") => {
                let sig = argv
                    .get(1)
                    .and_then(|s| s.trim_start_matches('-').parse::<i32>().ok())
                    .unwrap_or(0);
                let pid = argv.get(2).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                self.kills.lock().expect("kills").push((pid, sig));
                if self.killable.lock().expect("killable").contains(&pid) {
                    // The machine's table loses the row once the process is dead.
                    self.table.lock().expect("table").retain(|row| {
                        row.split_whitespace()
                            .nth(1)
                            .and_then(|p| p.parse::<u32>().ok())
                            != Some(pid)
                    });
                    (String::new(), 0)
                } else {
                    (format!("sh: kill: ({pid}) - No such process\n"), 1)
                }
            }
            Some("ps") => {
                // The mini `ps`: the `-p` list and the `-o` columns, over the canned table.
                let mut pids: Vec<u32> = Vec::new();
                let mut spec: Vec<String> = Vec::new();
                let mut i = 1;
                while i < argv.len() {
                    match argv[i].as_str() {
                        "-p" => {
                            if let Some(list) = argv.get(i + 1) {
                                pids = list.split(',').filter_map(|p| p.parse().ok()).collect();
                            }
                            i += 2;
                        }
                        "-o" => {
                            if let Some(s) = argv.get(i + 1) {
                                spec = s
                                    .split(',')
                                    .map(|c| c.trim_end_matches('=').to_string())
                                    .collect();
                            }
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
                let rows: Vec<Vec<String>> = self
                    .table
                    .lock()
                    .expect("table")
                    .iter()
                    .map(|l| {
                        l.split_whitespace()
                            .map(str::to_string)
                            .collect::<Vec<String>>()
                    })
                    .filter(|f| {
                        pids.is_empty()
                            || f.get(1)
                                .and_then(|p| p.parse::<u32>().ok())
                                .is_some_and(|p| pids.contains(&p))
                    })
                    .collect();
                let out: Vec<String> = rows
                    .iter()
                    .map(|f| {
                        spec.iter()
                            .map(|c| match c.as_str() {
                                "user" => f.first().cloned().unwrap_or_default(),
                                "pid" => f.get(1).cloned().unwrap_or_default(),
                                "ppid" => f.get(2).cloned().unwrap_or_default(),
                                "state" => f.get(3).cloned().unwrap_or_default(),
                                "etimes" => f.get(4).cloned().unwrap_or_default(),
                                "pcpu" => f.get(5).cloned().unwrap_or_default(),
                                "rss" => f.get(6).cloned().unwrap_or_default(),
                                "args" => f.iter().skip(7).cloned().collect::<Vec<_>>().join(" "),
                                other => other.to_string(),
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect();
                // A pid that is not there exits 1 with the rest still printed, as `ps` does.
                let exit = if rows.is_empty() { 1 } else { 0 };
                (
                    out.join("\n") + if out.is_empty() { "" } else { "\n" },
                    exit,
                )
            }
            Some("sh") => {
                // The table script: the whole table, the machine's own user filter having
                // matched every canned row.
                let rows = self.table.lock().expect("table").clone();
                (rows.join("\n") + if rows.is_empty() { "" } else { "\n" }, 0)
            }
            _ => (String::new(), 127),
        }
    }

    /// The poller's door: stdout. This fake answers; a test that wants a machine which cannot
    /// be reached uses a backend whose `run` refuses, as [`PlacedHost`] does.
    pub fn probe(&self, argv: &[String]) -> Result<String, crate::exec::ExecError> {
        Ok(self.step(argv).0)
    }

    /// The backend's door: an `Output`, as the machine would give it. A non-zero exit is the
    /// answer, not an error - only a machine that cannot be reached is one, and this fake is
    /// reachable.
    pub fn run(
        &self,
        argv: &[String],
    ) -> Result<crate::backend::Output, crate::backend::BackendError> {
        let (out, exit) = self.step(argv);
        Ok(crate::backend::Output {
            stdout: out.into_bytes(),
            stderr: Vec::new(),
            exit,
        })
    }
}

/// A placement that ANSWERS: [`ExecBackend::host_label`] names the machine, `run` goes
/// to a [`PlacedMachine`], and `processes_arc` hands out the process host the monitor polls
/// through - the shape a placed session's `ps`, `pkill` and `monitor` tests need. `processes`
/// is `None` for the tools that never reach a process host, and the monitor tests fill it in.
pub struct PlacedRemote {
    /// The name [`crate::backend::ExecBackend::host_label`] answers, as `SshBackend` spells one.
    pub host: String,
    pub machine: std::sync::Arc<PlacedMachine>,
    /// The process host the monitor polls through, when the test needs one.
    pub processes: Option<std::sync::Arc<dyn crate::exec::ProcessHost>>,
}

impl crate::backend::ExecBackend for PlacedRemote {
    fn run(
        &self,
        cmd: &crate::backend::Command,
    ) -> Result<crate::backend::Output, crate::backend::BackendError> {
        self.machine.run(&cmd.argv)
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, crate::backend::BackendError> {
        Err(crate::backend::BackendError::NotFound(path.to_string()))
    }
    fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), crate::backend::BackendError> {
        Err(crate::backend::BackendError::Unsupported(
            "a placed-machine fake writes nothing",
        ))
    }
    fn list(
        &self,
        _path: &str,
    ) -> Result<Vec<crate::backend::DirEntry>, crate::backend::BackendError> {
        Ok(Vec::new())
    }
    fn stat(&self, _path: &str) -> Option<crate::backend::DirEntry> {
        None
    }
    fn describe(&self) -> String {
        format!("{} over ssh", self.host)
    }
    fn processes_arc(&self) -> Option<std::sync::Arc<dyn crate::exec::ProcessHost>> {
        self.processes.clone()
    }
    fn processes(&self) -> Option<&dyn crate::exec::ProcessHost> {
        self.processes.as_deref()
    }
    fn host_label(&self) -> Option<String> {
        Some(self.host.clone())
    }
}

/// The red this helper exists for: a box whose global config signs every commit with a key it has
/// not got. A fixture repository must still commit, and the queue's landing rebases into one with
/// the daemon's environment, so what the repository says in its own config is the whole remedy.
#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod git_fixture {
    use super::*;

    /// Where a commit made in a fixture repository lands its message, with `box_config` inherited
    /// the way the daemon's own `git` inherits it - no [`git`] in between, on purpose.
    fn commit_inheriting(
        repo: &std::path::Path,
        box_config: &std::path::Path,
    ) -> std::process::Output {
        std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["commit", "-q", "-m", "a commit under the box's config"])
            .env("GIT_CONFIG_GLOBAL", box_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs")
    }

    /// The fixture spelling every harnessd repository used: an init and an identity, and signing
    /// left to whatever the box says - red until [`repo_config`] said it in the repository.
    #[test]
    fn a_fixture_repository_commits_under_a_box_that_signs() {
        let dir = std::env::temp_dir().join(format!("letibot-git-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).expect("a directory for the repository");
        let signing = dir.join("gitconfig");
        std::fs::write(
            &signing,
            "[commit]\n\tgpgsign = true\n[tag]\n\tgpgSign = true\n[gpg]\n\tprogram = \
             /nonexistent-gpg-for-this-test\n",
        )
        .expect("the box's config");

        let init = git(&repo).args(["init", "-q", "-b", "main"]).output();
        assert!(init.expect("git init").status.success(), "git init");
        repo_config(&repo);
        std::fs::write(repo.join("a.txt"), "one\n").expect("a file to commit");
        let added = git(&repo).args(["add", "-A"]).output();
        assert!(added.expect("git add").status.success(), "git add");

        let out = commit_inheriting(&repo, &signing);
        assert!(
            out.status.success(),
            "a fixture repository commits under the box's config: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Write an executable stub and return only once it can be exec'd: a file written then exec'd
/// races every fork, since a child holds the write descriptor until its own exec. The probe runs
/// the stub with no arguments, so a no-argument run must be harmless and quick; a stub whose bare
/// run leaves a mark or blocks takes [`write_exec`] and runs through [`spawn_exec`].
#[cfg(unix)]
pub fn write_stub(path: &std::path::Path, body: &str) {
    write_exec(path, body.as_bytes());
    let mut probe = std::process::Command::new(path);
    probe
        .env(STUB_PROBE, "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match spawn_until(&mut probe, std::time::Instant::now() + STUB_BUSY_BUDGET) {
        Ok(mut probe) => {
            let _ = probe.wait();
        }
        Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
            panic!("{} stayed busy for two seconds: {e}", path.display());
        }
        // Any other failure is the stub's own affair: a shebang for an interpreter this box has not
        // got is for the test to notice, and it was the test's to notice before the probe existed.
        Err(_) => {}
    }
}

/// Write an executable file so its name never exists half written: the bytes go to a unique name
/// beside the target, written by a child of this process, are chmod'd, and only then is the name
/// renamed into place. `fs::write` + `set_permissions` holds the real name open for writing for
/// the whole write, and every fork of the process keeps that descriptor until its own exec:
/// exec'ing the name in that window is `ETXTBSY`, and reading it is a truncated script.
#[cfg(unix)]
pub fn write_exec(path: &std::path::Path, body: &[u8]) {
    install_exec(path, body, 0o755);
}

/// [`write_exec`] for bytes that live in another file: a built binary a fixture puts on its PATH.
/// The source's mode carries over, with the owner's execute bit forced on.
#[cfg(unix)]
pub fn copy_exec(path: &std::path::Path, src: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let body = std::fs::read(src).unwrap_or_else(|e| panic!("read {}: {e}", src.display()));
    let mode = std::fs::metadata(src)
        .unwrap_or_else(|e| panic!("{}: {e}", src.display()))
        .permissions()
        .mode()
        | 0o100;
    install_exec(path, &body, mode);
}

/// The one place a fixture's executable is written and renamed into place.
///
/// The bytes go in through a child of this process, never through a descriptor this process holds:
/// a test binary forks constantly, and every fork keeps an open write descriptor until its own
/// exec, which a loaded box can put off for a long time. The name would then answer `ETXTBSY` to
/// every exec of it until that child was scheduled - the hole a temp name and a rename cannot
/// close, since the temp name's inode is the one the rename publishes. A child that writes the
/// file and exits leaves no descriptor on that inode in anyone, and the rename is what makes the
/// name exist, so a reader never sees half a script either.
#[cfg(unix)]
fn install_exec(path: &std::path::Path, body: &[u8], mode: u32) {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let tmp = exec_temp_name(path);
    let mut writer = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\"", "sh"])
        .arg(&tmp)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("{}: {e}", tmp.display()));
    {
        let mut pipe = writer.stdin.take().expect("a pipe to the writer");
        pipe.write_all(body)
            .unwrap_or_else(|e| panic!("{}: {e}", tmp.display()));
    }
    let wrote = writer
        .wait()
        .unwrap_or_else(|e| panic!("{}: {e}", tmp.display()));
    assert!(
        wrote.success(),
        "{}: the writer exited {wrote}",
        tmp.display()
    );
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|e| panic!("{}: {e}", tmp.display()));
    rename_exec(&tmp, path);
}

/// The temp name [`write_exec`] installs through: beside the target, so the rename stays inside one
/// filesystem, unique to this process and call, and hidden. A body streamed rather than written
/// whole starts here and ends at [`rename_exec`], after it has been chmod'd.
#[cfg(unix)]
pub fn exec_temp_name(path: &std::path::Path) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let name = path
        .file_name()
        .expect("an executable has a name to install under");
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(
        ".{}.letibot-tmp-{}-{seq}",
        name.to_string_lossy(),
        std::process::id()
    ))
}

/// The last step of an install: the new inode is in place and the rename is what makes the name
/// exist. Nothing in this process holds that inode for writing, so no fork of the caller can keep
/// the name busy; what [`spawn_exec`] waits out is the holder another process left behind.
#[cfg(unix)]
pub fn rename_exec(tmp: &std::path::Path, path: &std::path::Path) {
    std::fs::rename(tmp, path).unwrap_or_else(|e| {
        let _ = std::fs::remove_file(tmp);
        panic!("install {}: {e}", path.display());
    });
}

/// How long [`write_stub`]'s probe waits out `ETXTBSY`: the holder can be a child of the test's own
/// that lives a second, which is the case its test measures.
#[cfg(unix)]
const STUB_BUSY_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// How long [`spawn_exec`] waits: the holder is a fork on its way to its own exec, so this is a
/// fork's latency and not a service's.
#[cfg(unix)]
const EXEC_BUSY_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

/// The retry every `ETXTBSY` guard shares: `run` again while the kernel answers that the file is
/// busy, the wait doubling from 2 ms to 50 ms until `deadline`. Any other error comes back at once.
/// A run refused this way never forked, so the retry starts nothing twice.
#[cfg(unix)]
fn retry_busy<T>(
    mut run: impl FnMut() -> std::io::Result<T>,
    deadline: std::time::Instant,
) -> std::io::Result<T> {
    let mut backoff = std::time::Duration::from_millis(2);
    loop {
        match run() {
            Ok(ran) => return Ok(ran),
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                let now = std::time::Instant::now();
                if now >= deadline {
                    return Err(e);
                }
                std::thread::sleep(backoff.min(deadline - now));
                backoff = (backoff * 2).min(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// `cmd.spawn()` retried while the kernel answers `ETXTBSY`.
#[cfg(unix)]
fn spawn_until(
    cmd: &mut std::process::Command,
    deadline: std::time::Instant,
) -> std::io::Result<std::process::Child> {
    retry_busy(|| cmd.spawn(), deadline)
}

/// Run a file a test has just written: the `ETXTBSY` a fork leaves behind, holding the descriptor it
/// inherited, is waited out rather than failed on. See [`write_exec`].
#[cfg(unix)]
pub fn spawn_exec(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    spawn_until(cmd, std::time::Instant::now() + EXEC_BUSY_BUDGET)
}

/// [`spawn_exec`] for a process a test starts through a function that builds the command and spawns
/// it inside itself — `Proc::start` is one. The file the fixture wrote is the same file, so the same
/// fork can be holding its descriptor when that start runs, and the same wait applies: a caller
/// outside this crate cannot reach [`spawn_exec`] without owning the [`std::process::Command`].
#[cfg(unix)]
pub fn start_exec<T>(start: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    retry_busy(start, std::time::Instant::now() + EXEC_BUSY_BUDGET)
}

/// The fake `harnessd` a test starts in a daemon's place: it binds and accepts on its socket, and
/// waits. Its wait is `tests/support/lbt_stub.py`, the tree's one fake-daemon loop, copied beside
/// it: a case that panics or is killed leaves no `Drop` and no `kill` to reach a daemon otherwise.
#[cfg(unix)]
pub fn write_fake_harnessd(path: &std::path::Path) {
    let support =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/support/lbt_stub.py");
    std::fs::copy(&support, path.with_file_name("lbt_stub.py"))
        .expect("the fake-daemon wait loop is copied beside the stub");
    write_stub(
        path,
        r#"#!/bin/sh
[ $# -eq 0 ] && exit 0
sock=""
while [ $# -gt 0 ]; do
  case "$1" in
    --socket) sock="$2"; shift 2 ;;
    *) shift ;;
  esac
done
exec python3 "$(dirname "$0")/lbt_stub.py" --socket "$sock"
"#,
    );
}

/// The variable [`write_stub`]'s probe sets, for a stub whose real run takes no arguments either
/// and therefore cannot recognise the probe by `$#`. See that function.
#[cfg(unix)]
pub const STUB_PROBE: &str = "LETIBOT_STUB_PROBE";

/// The race [`write_exec`] and [`spawn_exec`] close, forced to happen, so the fix is measured rather
/// than waited for: the real failure is one run in three hundred under load. Linux only, since
/// `ETXTBSY` is its own.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::io::AsRawFd;
    use std::time::{Duration, Instant};

    const BODY: &str = "#!/bin/sh\n[ $# -eq 0 ] && exit 0\nexit 3\n";

    /// The race, in the shape the fix has to survive: a name whose inode a process holds open for
    /// writing is `ETXTBSY` to `execve`, and the window a plain write leaves is every fork inside
    /// it. Installing a fresh inode closes the name for good, and the descriptor one fork already
    /// carries is waited out by the spawn. Linux only, since `ETXTBSY` is its own.
    #[test]
    fn a_stub_a_forked_child_holds_is_replaced_whole_and_runs_at_once() {
        let dir = std::env::temp_dir().join(format!("letibot-write-stub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory for the stub");
        let stub = dir.join("held");

        let mut f = std::fs::File::create(&stub).expect("create");
        f.write_all(b"#!/bin/sh\nexit 9\n").expect("write");
        f.flush().expect("flush");
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("mode");
        // SAFETY: `fcntl` with `F_SETFD` and a zero: no state this process reads is touched, and
        // the descriptor is one this test owns.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFD, 0) };
        let mut holder = std::process::Command::new("sleep")
            .arg("1")
            .spawn()
            .expect("a holder to fork");

        let refused = std::process::Command::new(&stub)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect_err("the holder keeps the file busy");
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::ExecutableFileBusy,
            "the reproduction has to be the real one: {refused}"
        );
        drop(f);

        // The install does not wait for the holder: the name gains a new inode that nothing holds,
        // so it runs the new body while the child still sits on the old one.
        write_stub(&stub, BODY);
        assert_eq!(std::fs::read_to_string(&stub).expect("read"), BODY);
        assert_eq!(
            std::process::Command::new(&stub)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("the installed stub runs while the holder lives")
                .code(),
            Some(0),
            "the new body is the one that ran"
        );
        assert_eq!(holder.wait().expect("the holder exits").code(), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `spawn_exec` waits the holder out instead of failing on it: the holder here is a child that
    /// keeps the descriptor across its own exec for a third of a second, so the first attempt is
    /// `ETXTBSY` and the run is only had by retrying.
    #[test]
    fn a_busy_exec_is_retried_until_the_holder_lets_go() {
        let dir = std::env::temp_dir().join(format!("letibot-spawn-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory for the stub");
        let stub = dir.join("busy");
        write_exec(&stub, BODY.as_bytes());

        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&stub)
            .expect("a write descriptor on the stub");
        // SAFETY: as above — `F_SETFD` with a zero, on a descriptor this test owns.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFD, 0) };
        let mut holder = std::process::Command::new("sleep")
            .arg("0.3")
            .spawn()
            .expect("a holder to fork");
        drop(f);

        let mut run = std::process::Command::new(&stub);
        run.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let began = Instant::now();
        let mut ran = spawn_exec(&mut run).expect("the busy exec is waited out, not failed on");
        let waited = began.elapsed();
        assert_eq!(ran.wait().expect("the stub exits").code(), Some(0));
        assert!(
            waited >= Duration::from_millis(50),
            "spawn_exec answered in {waited:?}, before the holder can have let go of it"
        );
        assert_eq!(holder.wait().expect("the holder exits").code(), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same guard for a start the caller does not spell as a `spawn` — here a `Command::status`,
    /// which forks and waits inside itself, as `Proc::start` does. An error that is not `ETXTBSY`
    /// comes back from the attempt that met it rather than being waited on.
    #[test]
    fn a_busy_start_the_caller_wraps_is_waited_out_and_any_other_error_is_not() {
        let dir = std::env::temp_dir().join(format!("letibot-start-exec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory for the stub");
        let stub = dir.join("busy");
        write_exec(&stub, BODY.as_bytes());

        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&stub)
            .expect("a write descriptor on the stub");
        // SAFETY: as above — `F_SETFD` with a zero, on a descriptor this test owns.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETFD, 0) };
        let mut holder = std::process::Command::new("sleep")
            .arg("0.3")
            .spawn()
            .expect("a holder to fork");
        drop(f);

        let began = Instant::now();
        let ran = start_exec(|| {
            std::process::Command::new(&stub)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
        })
        .expect("the busy start is waited out, not failed on");
        assert_eq!(ran.code(), Some(0), "the stub ran, and late");
        assert!(
            began.elapsed() >= Duration::from_millis(50),
            "start_exec answered in {:?}, before the holder can have let go of it",
            began.elapsed()
        );
        assert_eq!(holder.wait().expect("the holder exits").code(), Some(0));

        let attempts = std::cell::Cell::new(0);
        let other: std::io::Result<()> = start_exec(|| {
            attempts.set(attempts.get() + 1);
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        });
        assert_eq!(other.unwrap_err().kind(), std::io::ErrorKind::NotFound);
        assert_eq!(
            attempts.get(),
            1,
            "an error that is not `ETXTBSY` is not waited on"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The helper hammered, at the volume a loaded test run reaches: 200 write-and-exec rounds over
    /// eight threads, with a ninth forking children without pause because an inherited descriptor
    /// is the whole cause. A round fails if the name was busy and not waited out, or if the script
    /// ran short — a truncated one leaves the shell's own exit, not the stub's `7`.
    #[test]
    fn two_hundred_write_and_exec_rounds_over_eight_threads_all_run_whole() {
        use std::sync::atomic::{AtomicBool, Ordering};
        const THREADS: usize = 8;
        const ROUNDS: usize = 200;
        let dir = std::env::temp_dir().join(format!("letibot-exec-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a directory for the stubs");

        let stop = Arc::new(AtomicBool::new(false));
        let storm = {
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    // Each of these is a fork of this process holding every descriptor open at the
                    // fork until its own exec; waiting for it keeps the box at forks, not at a heap
                    // of stopped children.
                    let _ = std::process::Command::new("sleep")
                        .arg("0.01")
                        .stdin(std::process::Stdio::null())
                        .status();
                }
            })
        };

        let per_thread = ROUNDS / THREADS;
        let workers: Vec<_> = (0..THREADS)
            .map(|worker| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for round in 0..per_thread {
                        let stub = dir.join(format!("stub-{worker}-{round}"));
                        let said = format!("round-{worker}-{round}");
                        write_exec(
                            &stub,
                            format!("#!/bin/sh\necho {said}\nexit 7\n").as_bytes(),
                        );
                        let mut run = std::process::Command::new(&stub);
                        run.stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::piped())
                            .stderr(std::process::Stdio::piped());
                        let ran = spawn_exec(&mut run)
                            .unwrap_or_else(|e| panic!("{}: {e}", stub.display()))
                            .wait_with_output()
                            .expect("the stub finishes");
                        assert_eq!(
                            String::from_utf8_lossy(&ran.stdout).as_ref(),
                            format!("{said}\n").as_str(),
                            "{} ran whole",
                            stub.display()
                        );
                        assert_eq!(
                            ran.status.code(),
                            Some(7),
                            "{} ran to its own exit, not the shell's: {}",
                            stub.display(),
                            String::from_utf8_lossy(&ran.stderr)
                        );
                        let _ = std::fs::remove_file(&stub);
                    }
                })
            })
            .collect();
        for worker in workers {
            assert!(worker.join().is_ok(), "a round of the 200 failed");
        }
        stop.store(true, Ordering::Relaxed);
        storm.join().expect("the fork storm ends");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
