//! The fixed tool set of the prompt HEAD: every built-in tool this build ships, with the
//! invariant schema [`Tool::head_schema`] gives it. A seat's own table narrows what can be CALLED
//! (the runtime registry), not what the head advertises; a call to a tool the seat does not hold
//! refuses by name in the runtime. The set and its text are a function of this build alone, so
//! every session on every box gets the same bytes and one server checkpoint serves them all.

use std::sync::Arc;

use crate::builtins;
use crate::runtime::Tool;
use crate::schema::ToolSchema;

/// The notes scope for a schema no call can reach: the schema never reads it.
struct NoNotes;

impl builtins::notes::NotesScope for NoNotes {
    fn workspace(&self) -> std::path::PathBuf {
        std::path::PathBuf::new()
    }
    fn global_dir(&self) -> std::path::PathBuf {
        std::path::PathBuf::new()
    }
    fn project_dir(&self) -> std::path::PathBuf {
        std::path::PathBuf::new()
    }
}

/// Every built-in tool this build ships, in one fixed order, rendered through `head_schema`.
pub fn schemas() -> Vec<ToolSchema> {
    static CACHE: std::sync::OnceLock<Vec<ToolSchema>> = std::sync::OnceLock::new();
    CACHE.get_or_init(build_schemas).clone()
}

/// The head's schemas with the `room` tool in another parameter shape. `Today` is the cached set
/// and no work at all, so the heads that say nothing about a shape pay exactly what they pay now;
/// the other shape replaces the one `room` entry, in place, and moves no other byte. A door asks
/// for it (`room_schema` in `providers.toml`); nothing here decides which door wants what.
pub fn schemas_with_room(room: builtins::room::RoomShape) -> Vec<ToolSchema> {
    let mut schemas = schemas();
    if room != builtins::room::RoomShape::Today {
        for s in schemas.iter_mut() {
            if s.name == builtins::room::TOOL {
                *s = builtins::room::head_schema_in(room);
            }
        }
    }
    schemas
}

fn build_schemas() -> Vec<ToolSchema> {
    let mut reg = crate::read_only_tools(Arc::new(builtins::retrieval::Unavailable))
        .expect("the read-only set registers");
    reg.register(Box::new(builtins::write::Write))
        .expect("write registers once");
    reg.register(Box::new(builtins::edit::Edit))
        .expect("edit registers once");
    reg.register(Box::new(builtins::bash::Bash::default()))
        .expect("bash registers once");
    for tool in [
        Box::new(builtins::jobs::JobList::new()) as Box<dyn Tool>,
        Box::new(builtins::jobs::JobOutput),
        Box::new(builtins::jobs::JobExtend),
        Box::new(builtins::jobs::JobResume),
        Box::new(builtins::jobs::JobWait),
        Box::new(builtins::jobs::JobKill::new()),
        Box::new(builtins::monitor::Monitor),
        Box::new(builtins::pkill::Pkill),
        Box::new(builtins::ps::Ps),
        Box::new(builtins::screen::ScreenTool::new()),
        Box::new(builtins::fanout::Fanout::new()),
        Box::new(builtins::scenario::Scenario::new()),
    ] {
        reg.register(tool).expect("an exec tool registers once");
    }
    reg.register(Box::new(builtins::notes::NotesTool::new(Arc::new(NoNotes))))
        .expect("notes registers once");
    reg.register(Box::new(builtins::verdict::ReviewVerdictTool::new(
        Arc::new(builtins::verdict::ReviewDesk::new()),
        "head",
    )))
    .expect("review_verdict registers once");
    let task: Arc<dyn builtins::task::TaskRunner> = Arc::new(builtins::task::NoTaskRunner);
    reg = crate::with_session_tools(
        reg,
        Arc::new(builtins::todo::TodoBoard::new(Vec::new())),
        None,
        None,
        None,
        task.clone(),
        Arc::new(builtins::skill::SkillRegistry::new(Vec::new())),
        builtins::skill::Seat::new(),
        Arc::new(builtins::lsp::LspConfig::default()),
        builtins::task::TaskReach::anywhere(),
        true,
    )
    .expect("the session tools register once");
    reg.register(Box::new(builtins::task::TaskResumeTool::new(task)))
        .expect("task_resume registers once");
    reg = crate::external_tools(reg, &crate::ExternalBackends::unattached())
        .expect("the external tools register once");
    builtins::intent::register_into(&mut reg, &builtins::intent::Wiring::standalone())
        .expect("the intent tools register once");
    reg.register(Box::new(builtins::host::Host))
        .expect("host registers once");
    reg.register(Box::new(builtins::sync_out::SyncOut))
        .expect("sync_out registers once");
    reg.register(Box::new(builtins::harness_view::HarnessView::new(
        Arc::new(builtins::harness_view::NoFacts),
    )))
    .expect("harness registers once");
    reg.register(Box::new(builtins::transcript::TranscriptTool::new(
        Arc::new(builtins::transcript::NoTranscript),
    )))
    .expect("transcript registers once");
    reg.register(Box::new(builtins::digest::DigestTool::new(
        Arc::new(builtins::transcript::NoTranscript),
        Arc::new(builtins::digest::NoDigest),
    )))
    .expect("digest registers once");
    reg.register(Box::new(builtins::decisions::DecisionsTool::new(Arc::new(
        builtins::decisions::NoDecisions,
    ))))
    .expect("decisions registers once");
    reg.head_schemas()
}

/// The head tool names, cached for the life of the process.
pub fn names() -> &'static std::collections::BTreeSet<String> {
    static NAMES: std::sync::OnceLock<std::collections::BTreeSet<String>> =
        std::sync::OnceLock::new();
    NAMES.get_or_init(|| schemas().into_iter().map(|s| s.name).collect())
}

/// Whether `name` is one of the build's fixed head tools (before a box adds its own plugin tools).
pub fn is_head_tool(name: &str) -> bool {
    names().contains(name)
}
