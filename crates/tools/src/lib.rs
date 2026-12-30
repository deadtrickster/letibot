//! The tool runtime and the built-ins: everything between a `ToolCall` leaving the
//! parser and a `TranscriptItem::ToolResult` returning to the transcript.
//!
//! A miss is self-correcting in the same call ([`builtins`]), malformed input is
//! salvaged ([`args`]), outcomes are closed ([`result`]), the gate sees every non-read
//! ([`schema::Access`]), and output is spilled, never truncated ([`spill`]).
//!
//! A tool schema is a stable prefix, so every tool ships even where this box cannot
//! back it: the refusal comes from the gate or the backend, and it names which.
//!
//! ```text
//!   ToolCall ──salvage──> args ──gate?──> Tool::invoke ──spill──> ToolResult
//!                                  │           │                        │
//!                            Adjudicator  ExecBackend            FileEdit ─> a head
//!                                                                (both sides)
//! ```

pub mod adjudicate;
pub mod args;
pub mod attach;
pub mod authorise;
pub mod backend;
/// The session's brief as authority for exactly the paths it names, and the mechanical
/// match that keeps it to that. See the module's own header for why the oracle cannot do this.
pub mod briefed;
pub mod builtins;
/// Which bash an operator's own `!` line is handed to: `exec::console`'s flags, with the
/// program chosen from what this box has, because a stock Mac's `/bin/bash` is 3.2 and
/// the rc is written for 4 or later.
pub mod console_bash;
/// A development instrument, not a runtime dependency: every gate decision a store
/// recorded, replayed through today's parser and gate, so "the parser reads more than it
/// did" is a number rather than an impression.
pub mod corpus_replay;
/// What a command CREATED on the host, so a tree the session built itself joins its view without a
/// card. Read as a difference of directory listings, because the command's own words are a claim.
pub mod created;
pub mod detect;
/// Docker for a seat: no engine socket by default, a labelling proxy when one is granted. A module
/// of its own rather than part of [`lifecycle`] because a proxy is not a reaper: the reaper reads the
/// labels the proxy puts on.
pub mod docker;
/// A project's `.env` files: which ones a placement carries, how one is parsed, and the env every
/// command of a session starts with.
pub mod dotenv;
pub mod edit;
pub mod edit_preview;
pub mod events;
pub mod exec;
pub mod files;
pub mod firecode;
pub mod firecode_route;
// `fanout` and `scenario`, and the engine under them: work on many hosts at once, each
// leg a job of that host's own table and a `process` record the daemon's supervisor owns.
pub mod fleet;
pub mod gatekeeper;
pub mod git;
pub mod grant;
pub mod grant_ledger;
/// The fixed prompt-head tool set.
pub mod head;
pub mod head_run;
pub mod heredoc;
pub mod intent;
pub mod late_grant;
pub mod lease;
pub mod lifecycle;
pub mod media;
pub mod mode;
pub mod notes_keeper;
pub mod notes_repo;
pub mod ownership;
pub mod permission;
pub mod profiles;
pub mod project_code;
pub mod provenance;
/// `providers.toml` read for its section NAMES only, so a refusal can say which file a word is in.
pub mod providers;
pub mod recall;
pub mod references;
pub mod remote;
pub mod result;
pub mod retired;
pub mod rpc;
pub mod runowner;
pub mod runtime;
pub mod schema;
pub mod secrets;
pub mod similarity;
pub mod spill;
pub mod stash;
/// The tests a change DELETES, RENAMES or REWRITES — what makes a landing need a reviewer rather
/// than only a green suite. Read by the review queue's brief and by `scripts/check-test-changes.sh`.
pub mod testchange;
pub mod view;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use adjudicate::{
    ActionClass, Adjudicable, AdjudicatedGate, AdjudicationDecision, AdjudicationRequest,
    AdjudicationRow, Adjudicator, AskAdjudicator, ConsoleAdjudicator, Cost, DecisionOption,
    DecisionOutcome, EffectScope, FlowRule, NoAdjudicator, OnTimeout, OptionKind, RequestKind,
    Reversibility, Tier, always_ask_options, never_write, permission_options,
};
pub use args::{Repair, SalvageError, Salvaged, salvage};
pub use attach::NotAttached;
pub use authorise::{
    AuthorisationOracle, AuthorisationTrail, Breaker, BreakerState, Budgeted, CorpusRow,
    CorpusSink, DenialNotice, DenialSink, ModelAdjudicator, ModelBrief, OperatorOverride,
    OracleAnswer, OracleScope, Reach, RecordingCorpusSink, RecordingDenialSink, ScriptedOracle,
    Speaker, TaskDirection, TrailProvenance, UnsureKind, Utterance, Widening, refusal_text,
};
pub use backend::{BackendError, Command, Detached, DirEntry, ExecBackend, HostBackend, Output};
pub use builtins::external::{ExternalBackends, ExternalDisclosure, ExternalWiring};
pub use edit::{ChangedSpan, FileEdit, FileText, Relax};
pub use events::{NullToolSink, RecordingToolSink, ToolEvent, ToolEventSink, payload_digest};
pub use exec::{
    Cgroup2, ExecError, HostProcesses, JobId, JobState, JobView, NoScopes, ProcessHost, Reaped,
    Reaping, ScopeId, ScopeKind, ScopeTree, SpawnRequest, Waited, exec_budget, host_tree,
};
pub use files::{FileLedger, Seen};
pub use intent::{
    ALWAYS_ASK, AlwaysAskRule, Baseline, BaselineVerdict, Intent, Region, ScopedIntent, SecretFlow,
    ShellTrust, Surroundings,
};
pub use profiles::{Profile, ProfileSource, Profiles};
pub use recall::{Evicted, Recall};
pub use result::{Envelope, Propagation, ToolResult, propagate};
pub use runtime::{
    Actor, DEFAULT_MAX_TOOLS, Gate, GateCall, GateDecision, Invocation, InvokeCtx, Limits,
    NoBoundary, RegisterError, Registry, Role, RoleError, Tool, ToolRuntime, command_of_argv,
    roles, standalone,
};
pub use schema::{Access, DescriptionFinding, ToolSchema, lint_description};
pub use spill::{
    FixedBudget, InlineBudget, MemoryStore, NoBudget, OutputCap, PerToolBudget, PredictedBudget,
    SpillContext, SpillEntry, SpillError, SpillRef, SpillStore, Spiller,
};
pub use view::{ViewAccess, ViewAsk, ViewGrants};

/// The read-only tool set, in the order the prompt lists them. Order is part of the stable prefix, so
/// reordering these re-prefills the whole conversation: it is written down once rather than assembled
/// per session.
pub fn read_only_tools(
    retrieval: std::sync::Arc<dyn builtins::retrieval::Retrieval>,
) -> Result<Registry, RegisterError> {
    use builtins::retrieval::Ask;
    let mut reg = Registry::new();
    reg.register(Box::new(builtins::read::Read))?;
    reg.register(Box::new(builtins::grep::Grep))?;
    reg.register(Box::new(builtins::glob::Glob))?;
    reg.register(Box::new(builtins::outline::OutlineTool))?;
    reg.register(Box::new(Ask::code(retrieval.clone())))?;
    reg.register(Box::new(Ask::corpus(retrieval)))?;
    reg.register(Box::new(builtins::read_blob::ReadBlob))?;
    // `recall` reads the map a compaction leaves, out of the same store `read_blob` reads, so
    // the two are registered together: what a compaction emptied out of the prompt is reachable
    // by one name or the other, and a map whose id no seat can open is a page of dead ends.
    reg.register(Box::new(builtins::recall::RecallTool))?;
    // `hosts` reads the operator's file at every call, so a machine added mid-session is
    // visible: a list in the prompt would go stale, and the prompt is a cached prefix, so
    // refreshing it would cost a re-prefill. It needs no infrastructure, so it lives here.
    reg.register(Box::new(builtins::hosts::HostsTool::new()))?;
    Ok(reg)
}

/// Add the session tool (`todo_write`) to a registry. It is not in [`read_only_tools`] because its board
/// is the session's own, yet the read-only roles name it, so every registry they resolve against must
/// hold it.
#[allow(clippy::too_many_arguments)] // one argument per door `todo_write` may reach through
pub fn with_session_tools(
    mut reg: Registry,
    board: std::sync::Arc<builtins::todo::TodoBoard>,
    children: Option<std::sync::Arc<dyn builtins::todo::ChildTodos>>,
    asks: Option<std::sync::Arc<dyn builtins::todo::AskLink>>,
    boards: Option<std::sync::Arc<dyn builtins::todo::Boards>>,
    task_runner: std::sync::Arc<dyn builtins::task::TaskRunner>,
    skills: std::sync::Arc<builtins::skill::SkillRegistry>,
    // The cell this session's tool names arrive in, filled by the daemon once its prefix is
    // composed: `skill` reads a skill's `requires` against it, and the registry is the daemon's.
    skill_seat: builtins::skill::Seat,
    lsp: std::sync::Arc<builtins::lsp::LspConfig>,
    reach: builtins::task::TaskReach,
    // `[tools] todo_write_partial`: a write with some bad entries keeps the good rows. The tool's
    // default is the same, so only a `false` in the operator's file travels.
    todo_partial: bool,
) -> Result<Registry, RegisterError> {
    // Both tools read the one board, so the read cannot answer about a different list than the
    // write moved: a session's plan has one holder, and these are its two doors.
    let read = builtins::todo::TodoReadTool::new(board.clone());
    let todo = match children {
        Some(children) => builtins::todo::TodoWriteTool::with_children(board, children),
        None => builtins::todo::TodoWriteTool::new(board),
    };
    let todo = todo.with_partial(todo_partial);
    // The room, for the one field that leaves this session: a row that waits on another session's
    // answer. Additive, so a runtime with no room keeps asking the operator and nothing else.
    let todo = match asks {
        Some(asks) => todo.with_asks(asks),
        None => todo,
    };
    // And the store, for the one wait that is a row on ANOTHER board: a seat's or a peer session's.
    // Additive the same way - without it the wait is refused by name rather than written.
    let todo = match boards {
        Some(boards) => todo.with_boards(boards),
        None => todo,
    };
    reg.register(Box::new(todo))?;
    // The same board, drawn and changed by nothing: a session's only door to its plan was the
    // write, so a model that wanted to look had to send an empty list and be refused as though it
    // were clearing the board. Seated beside the write, so a role that names one names both.
    reg.register(Box::new(read))?;
    // The children read the same corpus as the tool, so a `task {skills}` name is checked
    // against what `skill list` answers: a second registry would be a second answer to
    // "is there a skill called this".
    reg.register(Box::new(
        builtins::skill::SkillTool::new(skills.clone()).with_seat(skill_seat),
    ))?;
    reg.register(Box::new(builtins::lsp::LspTool::new(lsp)))?;
    // Both task doors ask the box's own taps whether a `where: firecode` child has a slot, so a
    // box whose every tap carries a guest moves the child to the parent's boundary instead of
    // starting a boot that waits minutes to die in `firecode up`. A registry built by hand keeps
    // `None` - no facts, no move - which is what keeps those tests box-independent.
    let vm_taps: std::sync::Arc<dyn builtins::task::VmCapacity> =
        std::sync::Arc::new(firecode::taps::Here);
    reg.register(Box::new(
        builtins::task::TaskTool::new(task_runner.clone())
            .with_skills(skills.clone())
            .with_capacity(vm_taps.clone())
            .with_roles(reach.roles.clone()),
    ))?;
    // `task_result` is seated with `task` and never without it: a handle that nothing can
    // collect is worse than no handle. `reach` is the SEAT's: the queue's own session reads and
    // corrects its reviewers, and no session it did not start.
    reg.register(Box::new(
        builtins::task::TaskResultTool::new(task_runner.clone()).with_reach(reach.clone()),
    ))?;
    // So is `task_message`: a seat that can start a child, read it and stop it but not
    // correct it has only two remedies when the child goes wrong, wait out a wrong answer
    // or throw the work away with `job_kill`.
    reg.register(Box::new(
        builtins::task::TaskMessageTool::new(task_runner.clone()).with_reach(reach.clone()),
    ))?;
    // And `task_model`, the fourth remedy: a child answering on the wrong model is neither a
    // message nor a kill - the work is right and the model under it is not. Same runner, same
    // reach: it moves a child this seat may already read, correct and stop, and no other's.
    reg.register(Box::new(
        builtins::task::TaskModelTool::new(task_runner.clone()).with_reach(reach.clone()),
    ))?;
    // And so is `task_start`, with the same runner as `task` because it is the same spawn
    // with the placement arranged first: a second runner would hand out handles that
    // `task_result` cannot collect.
    reg.register(Box::new(
        builtins::task::TaskStartTool::new(task_runner)
            .with_skills(skills)
            .with_capacity(vm_taps)
            .with_roles(reach.roles),
    ))?;
    // The merge queue, read: what a repository's queue runs before landing and what its
    // files suggest. Read-only, because the agent writes the `AGENTS.md` section with `edit`
    // and that is where the operator's approval is.
    reg.register(Box::new(builtins::merge_gate::MergeGate))?;
    // The plugin loop: a session's model writes a pane, builds it, tests it and loads it hot.
    // Seated with the daemon's own desk by `Harness::open`; here so a role that names the pair
    // resolves and says by name that no plugin host is behind it, rather than being absent.
    if reg.get(builtins::plugin::TOOL).is_none() {
        let desk: std::sync::Arc<dyn builtins::plugin::PluginDesk> =
            std::sync::Arc::new(builtins::plugin::NoPlugins);
        reg.register(Box::new(builtins::plugin::PluginTool::new(desk.clone())))?;
        reg.register(Box::new(builtins::plugin::PluginHooksTool::new(desk)))?;
    }
    // The merge queue from the model's side. The daemon registers the real one first, bound to
    // its session and store; anywhere else the seat still resolves and the tool says there is
    // no queue behind it.
    if reg.get(builtins::queue::TOOL).is_none() {
        reg.register(Box::new(builtins::queue::QueueTool::new(
            std::sync::Arc::new(builtins::queue::NoQueue),
        )))?;
    }
    // The host's room, the same shape as `queue` one arm up and for the same reason: a seat
    // that names `room` resolves on every registry this function builds and the tool then says
    // there is no coordinator behind it. The daemon replaces it with the session's own link.
    if reg.get(builtins::room::TOOL).is_none() {
        reg.register(Box::new(builtins::room::RoomTool::new(
            std::sync::Arc::new(builtins::room::NoRoom),
        )))?;
    }
    // And a watch, the same shape: the rule it files lives in the coordinator, so a seat with no
    // coordinator behind it is told that rather than being believed.
    if reg.get(builtins::room_watch::TOOL).is_none() {
        reg.register(Box::new(builtins::room_watch::RoomWatchTool::new(
            std::sync::Arc::new(builtins::room::NoRoom),
        )))?;
    }
    // The host's own changelog, the same shape as `room` one arm up: with no config dir
    // behind it the tool says so rather than guessing one and writing into the operator's
    // real one. The daemon replaces it with the session's own scope.
    if reg.get(builtins::changelog::TOOL).is_none() {
        reg.register(Box::new(builtins::changelog::HostChangelogTool::nowhere()))?;
    }
    // This box's own settings, and the same shape one arm down: `read` and `settings` still
    // answer because they change nothing, and `set` refuses before it runs anything.
    if reg.get(builtins::host_config::TOOL).is_none() {
        reg.register(Box::new(builtins::host_config::HostConfigTool::nowhere()))?;
    }
    // Letibot's own configuration, and `queue`'s shape once more: `explain` answers from the
    // reference alone, and `show`/`propose` say by name that no config dir is behind this
    // registry rather than guessing one and reading the operator's.
    if reg.get(builtins::config::TOOL).is_none() {
        reg.register(Box::new(builtins::config::ConfigTool::new(
            std::sync::Arc::new(builtins::config::NoConfig),
        )))?;
    }
    // The model's own verbs on its own session. Registered here for the reason `room` is: a
    // role that names one resolves on every registry this crate builds, and the tool then says there
    // is no session behind it. The daemon seats its own desk at open.
    register_self_verbs(
        &mut reg,
        std::sync::Arc::new(builtins::session_self::NoSession),
    )?;
    Ok(reg)
}

/// The three self-scoped verbs over one desk: verbs a session causes on itself, and on no other.
/// A verb already in the registry is left alone, which is the tree's rule for a stub: the daemon
/// registers the session's real desk before `with_session_tools` seats the no-session one.
pub fn register_self_verbs(
    reg: &mut Registry,
    desk: std::sync::Arc<dyn builtins::session_self::SessionSelf>,
) -> Result<(), RegisterError> {
    for tool in [
        Box::new(builtins::session_self::ReseatSelf::new(desk.clone())) as Box<dyn Tool>,
        Box::new(builtins::session_self::CompactSelf::new(desk.clone())) as Box<dyn Tool>,
        Box::new(builtins::session_self::NagPauseSelf::new(desk)) as Box<dyn Tool>,
    ] {
        if reg.get(&tool.schema().name).is_some() {
            continue;
        }
        reg.register(tool)?;
    }
    Ok(())
}

/// Add the tools that need infrastructure this box does not run. Registered, not seated: the registry is
/// a superset and the role decides what a session's prompt carries. MCP's own tools are not here, since
/// their schemas are the server's; the two catalogue doors are.
pub fn external_tools(
    mut reg: Registry,
    backends: &ExternalBackends,
) -> Result<Registry, RegisterError> {
    use builtins::external::{
        github::Github,
        mcp::{McpCall, McpSearch},
        web::{WebFetch, WebSearch},
    };
    reg.register(Box::new(WebSearch::new(backends.search.clone())))?;
    reg.register(Box::new(WebFetch::new(backends.fetch.clone())))?;
    reg.register(Box::new(Github::new(backends.github.clone())))?;
    reg.register(Box::new(McpSearch {
        catalog: backends.mcp.clone(),
    }))?;
    reg.register(Box::new(McpCall {
        catalog: backends.mcp.clone(),
    }))?;
    Ok(reg)
}

/// The write tool set: the read-only ones plus `write` and `edit`. Registering them is not being able to use
/// them: the gate must admit the call, since the default boundary refuses, and the backend must have been
/// opened writable. A refusal names which of the two stopped it.
pub fn coder_tools(
    retrieval: std::sync::Arc<dyn builtins::retrieval::Retrieval>,
) -> Result<Registry, RegisterError> {
    let mut reg = read_only_tools(retrieval)?;
    reg.register(Box::new(builtins::write::Write))?;
    reg.register(Box::new(builtins::edit::Edit))?;
    Ok(reg)
}

/// The exec tool set: `bash`, the job tools and `monitor`, on top of the read-only ones. The same three
/// mechanisms one capability further out, and a backend opened executable fails rather than degrading
/// without a cgroup v2 subtree, since a process with no owner is a leak.
pub fn runner_tools(
    retrieval: std::sync::Arc<dyn builtins::retrieval::Retrieval>,
) -> Result<Registry, RegisterError> {
    runner_tools_with(retrieval, builtins::bash::ForegroundPolicy::default())
}

/// [`runner_tools`] with `bash` under the given foreground policy.
pub fn runner_tools_with(
    retrieval: std::sync::Arc<dyn builtins::retrieval::Retrieval>,
    foreground: builtins::bash::ForegroundPolicy,
) -> Result<Registry, RegisterError> {
    let mut reg = read_only_tools(retrieval)?;
    reg.register(Box::new(
        builtins::bash::Bash::default().with_foreground(foreground),
    ))?;
    // No runner here: this is the set for a runtime that starts no children, so the listing is
    // this session's own and says so.
    reg.register(Box::new(builtins::jobs::JobList::default()))?;
    reg.register(Box::new(builtins::jobs::JobOutput))?;
    reg.register(Box::new(builtins::jobs::JobWait))?;
    reg.register(Box::new(builtins::jobs::JobExtend))?;
    reg.register(Box::new(builtins::jobs::JobResume))?;
    reg.register(Box::new(builtins::jobs::JobKill::new()))?;
    reg.register(Box::new(builtins::monitor::Monitor))?;
    // Work on many machines, registered with the exec surface and proved by nothing here: a registry that
    // names a role's tool and does not hold it is refused at resolve. The daemon binds the process book so
    // a started branch is a supervisor record.
    reg.register(Box::new(builtins::fanout::Fanout::new()))?;
    reg.register(Box::new(builtins::scenario::Scenario::new()))?;
    Ok(reg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry a session opens against: the read-only set plus the tools
    /// [`with_session_tools`] seats beside it, and nothing a daemon would add.
    fn session_registry() -> Registry {
        let reg = read_only_tools(std::sync::Arc::new(builtins::retrieval::Unavailable))
            .expect("the read-only registry");
        with_session_tools(
            reg,
            std::sync::Arc::new(builtins::todo::TodoBoard::new(Vec::new())),
            None,
            None,
            None,
            std::sync::Arc::new(builtins::task::NoTaskRunner),
            std::sync::Arc::new(builtins::skill::SkillRegistry::default()),
            builtins::skill::Seat::new(),
            std::sync::Arc::new(builtins::lsp::LspConfig::default()),
            builtins::task::TaskReach::anywhere(),
            true, // `[tools] todo_write_partial`, the default
        )
        .expect("the session tools register")
    }

    #[test]
    fn the_m1_tool_set_fits_under_the_ceiling() {
        // The seat's ceiling is a hard stop, and the set that ships must be seatable by
        // the role that ships it.
        //
        // `todo_write` is a session tool, so it is not in `read_only_tools` - but the role
        // names it, and a role naming a tool nobody registers is the failure this test
        // exists to catch.
        let reg = session_registry();
        // The ceiling binds what a SESSION is given, not what the registry holds: this one
        // is a superset on purpose, so the number that has to fit is the resolved seat's.
        let seated = reg.resolve_role(&roles::m1_orchestrator()).unwrap();
        // `room` resolves here because `with_session_tools` registers a `NoRoom` behind it -
        // the rule this test is about: a role that names a tool must resolve on any registry
        // this crate builds, and the tool then says what is not behind it.
        assert_eq!(seated.len(), 11, "{:?}", seated.names());
        assert!(seated.len() <= DEFAULT_MAX_TOOLS, "{} tools", seated.len());
    }

    /// The board's read is where the board's write is: the registry a session opens against holds
    /// both, and both seats that are not the operator's own name it - a `task` child (`coder`,
    /// which is the seat a profile naming none gets) and a session `leticode` starts for a Claude
    /// Code conversation. `tests/wired.rs` is the same claim over the real sessions.
    #[test]
    fn todo_read_is_registered_and_both_seats_name_it() {
        let reg = session_registry();
        assert!(
            reg.get("todo_read").is_some(),
            "`with_session_tools` does not register the board's read"
        );
        for (whose, role) in [
            ("a child", roles::m2_coder()),
            ("a leticode session", roles::leticode()),
        ] {
            assert!(
                role.tools.iter().any(|t| t == "todo_read"),
                "{whose} does not name `todo_read`: {:?}",
                role.tools
            );
        }
    }

    #[test]
    fn every_built_in_declares_read_access_and_a_usage_description() {
        let reg = read_only_tools(std::sync::Arc::new(builtins::retrieval::Unavailable)).unwrap();
        for s in reg.schemas() {
            assert_eq!(s.access, Access::Read, "{} is not read-only", s.name);
            assert_eq!(
                lint_description(&s.description),
                vec![],
                "{}'s description says what the data contains",
                s.name
            );
            assert!(
                !s.description.is_empty() && s.description.len() < 800,
                "{}'s description is {} bytes",
                s.name,
                s.description.len()
            );
        }
    }

    #[test]
    fn the_prompt_json_is_stable_across_builds() {
        // The stable prefix is content-addressed, so this string is a cache key.
        let reg = read_only_tools(std::sync::Arc::new(builtins::retrieval::Unavailable)).unwrap();
        let a = reg.tools_json();
        let b = reg.tools_json();
        assert_eq!(a, b);
        assert!(a[0].starts_with(r#"{"type":"function","function":{"name":"read","#));
    }
}
