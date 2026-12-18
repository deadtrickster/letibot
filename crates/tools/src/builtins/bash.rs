//! `bash`: run a command in the workspace, in a cgroup that owns its lifetime.
//! Unlike a shell, the process it starts has an owner, and the two commands a model reaches for
//! most, kill-by-pattern and wait-by-pattern, are answered by tools with no pattern in them.

use std::time::Duration;

use letibot_transcript::{Backgrounding, text::tail_lines};
use serde_json::Value;

use crate::exec::memory::{
    Ask, Decision, Machine, MemoryAsk, MemoryGrant, MemoryPolicy, PolicySource,
};
use crate::exec::predicate::{Verdict, annotation, refusal};
use crate::exec::terminal;
use crate::exec::{JobState, ProcessHost, Promotion, ScopeKind, SpawnRequest, Waited};
use crate::runtime::{Invocation, InvokeCtx, OperatorRun, Tool, WantedNow};
use crate::schema::{Access, ToolSchema};

/// The `bash` tool. It carries the operator's memory policy because the policy is part of what
/// its description says, and the description is fixed when the session opens.
#[derive(Debug, Default)]
pub struct Bash {
    memory: MemoryPolicy,
    foreground: ForegroundPolicy,
    /// Whether this session's model has been told that some modified files are past the
    /// snapshot budget. Said once: it is a fact the model can do nothing about.
    snapshot_budget_said: std::sync::atomic::AtomicBool,
    /// The reason the last uncapped note gave, `None` while caps hold. An uncapped daemon stays
    /// uncapped, so the note is said once and again only when the reason or the state changes.
    uncapped_said: std::sync::Mutex<Option<String>>,
    /// `[boundary] firecode_only`: where a call that runs a listed program goes instead.
    route: Option<crate::firecode_route::FirecodeRoute>,
    /// A reviewer's seat: whole-suite test runs are refused, since the gate runs the suite.
    refuse_whole_suites: bool,
    /// The work tree each run directory is in, remembered: a session runs nearly all of its
    /// commands in the same place, and a `rev-parse` per call would be a third git call on every one.
    trees: std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, std::path::PathBuf>>,
    /// Each declared host's placement root, read once: the directories the reaper owns. A file read
    /// and an `eprintln` per call would be a cost for a check nobody asked for.
    placement_roots: std::sync::OnceLock<Vec<(String, std::path::PathBuf)>>,
}

impl Bash {
    /// `bash` under the operator's `[memory]` settings.
    pub fn with_memory(memory: MemoryPolicy) -> Bash {
        Bash {
            memory,
            ..Bash::default()
        }
    }

    /// Route calls that run a `[boundary] firecode_only` program into the session's VM.
    pub fn with_firecode_route(
        mut self,
        route: Option<crate::firecode_route::FirecodeRoute>,
    ) -> Bash {
        self.route = route;
        self
    }

    /// The route's answer for `command`: `Err` is the finished call, `Ok` the notes about what
    /// the analysis could not read when no listed program runs.
    fn routed(
        &self,
        ctx: &InvokeCtx<'_>,
        command: &str,
        args: &Value,
    ) -> Result<Vec<String>, Box<Invocation>> {
        use crate::firecode_route::{examine, script_of};
        let Some(route) = &self.route else {
            return Ok(Vec::new());
        };
        let workspace = ctx.backend.workspace_path();
        let at = |p: &str| match (&workspace, p.starts_with('/')) {
            (Some(w), false) => format!("{w}/{p}"),
            _ => p.to_string(),
        };
        let seen = examine(command, &route.only, &|p| {
            script_of(ctx.backend.read(&at(p)))
        });
        let Some(hit) = seen.hit else {
            return Ok(seen
                .unseen
                .iter()
                .map(|u| {
                    format!(
                        "firecode_only: not checked, {u}. It ran in the seat, where the listed \
                         programs are denied, so it fails there rather than running"
                    )
                })
                .collect());
        };
        let key = format!(
            "`{}` is listed in `[boundary] firecode_only` at {}",
            hit.program, hit.listed.from
        );
        if args
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return Err(Box::new(Invocation::not_run(
                "a firecode-only call cannot run in the background",
                format!(
                    "{key}, so this call runs in a firecode VM, and that route is foreground only. \
                     Nothing was run. Call again without `background`."
                ),
            )));
        }
        let cwd = at(args.get("cwd").and_then(|v| v.as_str()).unwrap_or("."));
        match route.vm.run(command, &cwd) {
            Err(why) => Err(Box::new(Invocation::not_run(
                format!(
                    "`{}` runs only in firecode, and the route is not available",
                    hit.program
                ),
                format!(
                    "{key}, so this call may not run in the seat. It was not run: {why}. Fix \
                     firecode on this host (`firecode doctor`) or remove the key. A child placed \
                     with `task {{ where: \"firecode\" }}` is the other route."
                ),
            ))),
            Ok(routed) => {
                let full = String::from_utf8_lossy(&routed.output.stdout).into_owned();
                let (mut text, capped) = tail_lines(&full, MAX_INLINE_LINES, MAX_INLINE_BYTES);
                if capped {
                    text.push_str("\n[output capped inline, the tail is kept]");
                }
                if routed.output.exit != 0 {
                    text.push_str(&format!(
                        "\n\n[exit {}] the command ran and exited non-zero. That is the \
                         command's answer, not a harness failure.",
                        routed.output.exit
                    ));
                }
                // A change the guard could not undo leads the result, ahead of the output.
                let (alarms, notes): (Vec<String>, Vec<String>) = routed
                    .notes
                    .into_iter()
                    .partition(|n| n.starts_with("REFUSED-NOT-RESTORED"));
                if !alarms.is_empty() {
                    text = format!("{}\n\n{text}", alarms.join("\n"));
                }
                let mut inv = Invocation::ok(text)
                    .with_note(format!("ran in firecode, not in the seat: {key}"));
                for n in notes {
                    inv = inv.with_note(n);
                }
                Err(Box::new(inv))
            }
        }
    }

    /// `bash` under the operator's `[exec]` foreground settings.
    pub fn with_foreground(mut self, foreground: ForegroundPolicy) -> Bash {
        self.foreground = foreground;
        self
    }

    /// Refuse whole-suite test, bench and workspace build runs (see [`crate::exec::suite`]).
    pub fn refusing_whole_suites(mut self, on: bool) -> Bash {
        self.refuse_whole_suites = on;
        self
    }

    /// The git work tree a run directory is in, asked of git once per directory: `None` when it is
    /// in none, which is the answer that switches the whole sweep off. A miss is not remembered,
    /// because a session may `git init` a directory after the first call there.
    fn tree_of(&self, dir: &std::path::Path) -> Option<std::path::PathBuf> {
        if let Some(known) = self
            .trees
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(dir)
        {
            return Some(known.clone());
        }
        let found = crate::detect::tree(dir)?;
        self.trees
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(dir.to_path_buf(), found.clone());
        Some(found)
    }
}

/// The directory a command runs in, as a host path: the backend's root joined with the
/// root-relative `cwd` its spawn is given. `None` for a backend whose files are on another host,
/// where a local `git status` would read a tree the command never touched.
fn run_dir(ctx: &InvokeCtx<'_>, cwd: &str) -> Option<std::path::PathBuf> {
    if ctx.backend.host_label().is_some() {
        return None;
    }
    let root = std::path::PathBuf::from(ctx.backend.root_path()?);
    Some(root.join(ctx.backend.workdir(cwd).ok()?))
}

/// The sweep this tree gives, or `None` outside a work tree - which is what switches the whole thing
/// off rather than guessing at mtimes.
type Sweep = crate::detect::Sweep;

/// What the command changed, attached to its result as one excerpt per file: up to
/// [`MAX_DRAWN_DIFFS`] are drawn, the rest named with a count. `wrote` is the runtime's provenance
/// sink, so bytes this session's own command wrote do not read as a second writer's later.
fn attach_changes(
    inv: &mut Invocation,
    command: &str,
    sweep: &Sweep,
    files: &crate::files::FileLedger,
    writes_with: crate::runtime::WritesWith,
    wrote: &dyn Fn(&str, &[u8]),
) {
    let found = sweep.found();
    let vcs = crate::intent::vcs_verbs(command);
    let moved = if vcs.is_empty() {
        0
    } else {
        crate::detect::moved(&sweep.tree, &sweep.base, &found.changed)
    };
    if found.changed.is_empty() && moved == 0 {
        return;
    }
    for (edit, spelling) in found.edits.iter().zip(&found.spelled) {
        files.mark_whole(spelling, edit.after.as_bytes());
        wrote(spelling, edit.after.as_bytes());
        inv.edits.push(edit.clone());
    }
    let changed = if vcs.is_empty() {
        changed_note(&found.changed, inv.edits.len())
    } else {
        vcs_note(&vcs, moved, &found.changed)
    };
    let note = match writes_with.after_a_command() {
        Some(advice) if vcs.is_empty() => format!("{changed}. {advice}"),
        _ => changed,
    };
    // First, so a folded row, which shows one line, shows this one.
    inv.notes.insert(0, note);
}

/// How many changed files are drawn - the sweep's own cap, named here because the note below speaks of
/// it.
pub const MAX_DRAWN_DIFFS: usize = crate::detect::MAX_DRAWN_DIFFS;

/// The changed files, one line after the sentence that counts them, with the denominator: "and N
/// more" with no total is a number nobody can act on.
fn listed(changed: &[String]) -> String {
    let names: Vec<&str> = changed
        .iter()
        .take(MAX_DRAWN_DIFFS)
        .map(String::as_str)
        .collect();
    match changed.len().saturating_sub(names.len()) {
        0 => names.join(", "),
        more => format!("{}, and {more} more files", names.join(", ")),
    }
}

/// What the command changed, in the model's own reading: a count on the first line, the paths on
/// the next. Provenance is said every time: a detected change was not adjudicated as an edit.
fn changed_note(changed: &[String], drawn: usize) -> String {
    let n = changed.len();
    let list = listed(changed);
    match (drawn, n) {
        (0, 1) => format!("this command changed `{list}`, and no diff could be read back for it"),
        (0, _) => format!(
            "this command changed {n} files, and no diff could be read back for any of them - \
             `git diff` is the one to read\n{list}"
        ),
        (1, 1) => format!("this command changed `{list}` - by the command, not `edit`"),
        (d, n) if d == n => {
            format!("this command changed {n} files - by the command, not `edit`\n{list}")
        }
        (d, n) => format!(
            "this command changed {n} files - by the command, not `edit`; {d} of them are drawn \
             and `git diff` is the one to read for the rest\n{list}"
        ),
    }
}

/// A VCS command's change in one line: what ran, how many files it moved on its way, and what is
/// left changed. The paths of the net change follow on the next line, since those are its diffs.
fn vcs_note(vcs: &[(&'static str, String)], moved: usize, net: &[String]) -> String {
    let tool = vcs.first().map(|v| v.0).unwrap_or("git");
    let mut verbs: Vec<(String, usize)> = Vec::new();
    for (_, v) in vcs {
        match verbs.iter_mut().find(|(w, _)| w == v) {
            Some((_, n)) => *n += 1,
            None => verbs.push((v.clone(), 1)),
        }
    }
    let verbs: Vec<String> = verbs
        .into_iter()
        .map(|(v, n)| if n > 1 { format!("{v} ×{n}") } else { v })
        .collect();
    let files = |n: usize| {
        if n == 1 {
            "1 file".to_string()
        } else {
            format!("{n} files")
        }
    };
    let head = format!(
        "{tool}: {} · {} moved · net change: {}",
        verbs.join(", "),
        files(moved),
        if net.is_empty() {
            "none".to_string()
        } else {
            files(net.len())
        }
    );
    if net.is_empty() {
        head
    } else {
        format!("{head}\n{}", listed(net))
    }
}

/// `[exec]` in `leticode.toml`: how long a model's foreground call runs before the runtime
/// moves it to the background (`auto_background`) or only advises it (off).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundPolicy {
    pub auto_background: bool,
    pub threshold: Duration,
}

impl Default for ForegroundPolicy {
    fn default() -> Self {
        ForegroundPolicy {
            auto_background: true,
            threshold: SLOW_FOREGROUND,
        }
    }
}

/// What goes inline before the cap bites. Both are reported when they do.
const MAX_INLINE_BYTES: usize = 30_000;
const MAX_INLINE_LINES: usize = 400;

/// The default kill deadline, two minutes.
/// A foreground command still running after this is killed, and the result says how to ask for more:
/// `timeout_ms` raises it, `background: true` removes it, and the operator's own run has none.
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// The longest a deadline may be asked for.
const MAX_TIMEOUT_MS: u64 = 600_000;

/// The `memory` argument's description, with the operator's two numbers in it. Rendered from the
/// policy rather than from what is free, because the schema is part of the session's stable
/// prefix.
fn memory_arg(p: &MemoryPolicy) -> String {
    format!(
        "Memory cap: size (`512M`, `4G`) or fraction of free memory at start (`0.25`, `25%`). \
         Omitted, the command runs under {} — {}. Up to {} is granted at once; more, or \
         `uncapped`, asks the operator first and does not start unless they agree. The result \
         says when killed at or near the cap.",
        p.default,
        p.default_from.describe(),
        p.ceiling
    )
}

/// The sentence the description ends with: the default in force and who set it, and the one class
/// of command that is REFUSED under the built-in default instead of measured afterwards, with the
/// two ways out. A model reads this before its first call, and a build killed at 64 MiB is the
/// defect it exists to prevent.
fn default_sentence(p: &MemoryPolicy) -> String {
    format!(
        " **A call that names no `memory` runs under {}** ({}). When that default is the built-in \
         one, a compiler, linker or build driver (`cargo`, `rustc`, `go`, `make`, `cc`, `ld`, \
         `cmake`, `ninja`) is REFUSED before it starts rather than killed at the cap - a build \
         outgrows it, and a job killed at it leaves what it was writing partial or gone: name \
         `memory` on the call (a link usually wants gigabytes), or raise the default with \
         `[memory] default` in the project's leticode.toml.",
        p.default,
        p.default_from.describe()
    )
}

/// The memory note a model call's result carries: nothing for a run inside its cap, one clause
/// for a kill, a near-cap run or a cap that could not be set. `said` is the session's last
/// uncapped reason, so the same reason is not repeated.
fn memory_note(job: &crate::exec::jobs::Job, said: &mut Option<String>) -> Option<String> {
    use crate::exec::MemoryCap;
    let used = job.memory_used();
    let state = match job.memory_cap() {
        MemoryCap::Uncapped { asked, why } if said.as_deref() != Some(why.as_str()) => {
            *said = Some(why.clone());
            Some(format!(
                "memory: ran UNCAPPED — {} was asked for and could not be set: {why}{}. Later \
                 calls run the same way and are not noted again until this changes",
                crate::exec::human_bytes(*asked),
                used.map(|u| format!("; it peaked at {}", crate::exec::human_bytes(u.peak)))
                    .unwrap_or_default()
            ))
        }
        MemoryCap::Uncapped { .. } => None,
        MemoryCap::Capped(cap) if said.take().is_some() => Some(format!(
            "memory: caps hold again — this call ran under its {} cap",
            crate::exec::human_bytes(*cap)
        )),
        _ => None,
    };
    let usage = match used {
        Some(u) if u.killed_at_cap() => Some(format!(
            "the kernel killed {} process(es) inside it at the cap",
            u.oom_kills
        )),
        Some(u) if u.near_its_cap() => Some(format!(
            "memory: {} — this command used nearly all of its cap; pass a larger `memory` if \
             it needs more.",
            u.clause()
        )),
        _ => None,
    };
    match (state, usage) {
        (Some(s), Some(u)) => Some(format!("{s}; {u}")),
        (s, u) => s.or(u),
    }
}

impl Bash {
    /// The cap this call runs under, or the result that says why it did not start. `machine` is the
    /// BACKEND's, read by the caller once so the build refusal and the decision see one reading: a
    /// placement's cap is decided from its host's memory and never from this box's, and
    /// [`decide_memory`] is where that rule is.
    fn memory_for(
        &self,
        ctx: &InvokeCtx<'_>,
        command: &str,
        args: &Value,
        machine: &Machine,
    ) -> Result<Option<u64>, Box<Invocation>> {
        decide_memory(&self.memory, command, args, machine, &mut |q| {
            ctx.grant_memory(q)
        })
    }
}

/// The refusal a build meets under the BUILT-IN cap, or `None` when the cap in force is anybody's
/// but the built-in default. A compile or a link outgrows 64 MiB and a job killed at its cap leaves
/// what it was writing partial or gone, so this class is refused before anything starts instead of
/// measured afterwards. Three facts and no more: the cap in force, why this command is in the class,
/// and the two ways out.
fn refuse_a_build_under_the_default(
    policy: &MemoryPolicy,
    command: &str,
    args: &Value,
    machine: &Machine,
) -> Option<Invocation> {
    if policy.default_from != PolicySource::BuiltIn {
        return None;
    }
    let ask = Ask::parse(args.get("memory").and_then(|v| v.as_str())).ok()?;
    if ask != Ask::Default {
        return None;
    }
    // The cap in force is the one [`crate::exec::memory::decide`] grants, so a box or a placement
    // where no cap can be set - a Mac, a host that did not answer - refuses nothing: there is no
    // cap to outgrow.
    let Decision::Grant(cap) = crate::exec::memory::decide(policy, ask, machine) else {
        return None;
    };
    let program = crate::exec::build::build_program(command)?;
    let cap = crate::exec::human_bytes(cap);
    Some(Invocation::not_run(
        format!(
            "`{program}` is a build and this call named no `memory`, so it would run under the \
             built-in default of {cap} - it was NOT started"
        ),
        format!(
            "nothing was run. A build is the one class of command refused BEFORE it starts rather \
             than killed at its cap: `{program}` compiles and links in one process, a link \
             regularly needs gigabytes, and a job killed at its cap leaves what it was writing \
             partial or gone - a linker deletes the file it was producing.\n\n\
             The cap in force here is {cap}, the built-in default, because this call named no \
             `memory` and no leticode.toml above the work sets a `[memory] default` of its own.\n\n\
             Two ways out:\n\n\
             1. Name `memory` on this call - a link usually wants gigabytes, and an ask of a size \
             up to the ceiling is granted at once: `memory: \"8G\"`.\n\
             2. Raise the default for the project, in the `leticode.toml` at or above the work:\n\n\
             \x20   [memory]\n\
             \x20   default = \"8G\"\n\n\
             Every call of it that names no `memory` then runs under that, this one included.\n\n\
             A command that is not a build is unaffected: it runs under the default exactly as \
             before."
        ),
    ))
}

/// The memory rule as a tool call meets it: the ask parsed, the decision, and the card when the
/// decision is the operator's. The machine and the door to the operator are handed in, so a test
/// can prove the numbers come from the placement's host with no ssh and no person.
fn decide_memory(
    policy: &MemoryPolicy,
    command: &str,
    args: &Value,
    machine: &Machine,
    grant: &mut dyn FnMut(&MemoryAsk) -> MemoryGrant,
) -> Result<Option<u64>, Box<Invocation>> {
    let ask = Ask::parse(args.get("memory").and_then(|v| v.as_str())).map_err(|e| {
        Box::new(Invocation::failed(
            "bash's `memory` is not an amount",
            format!("nothing was run. {e}."),
        ))
    })?;
    match crate::exec::memory::decide(policy, ask, machine) {
        Decision::Uncapped => Ok(None),
        Decision::Grant(b) => Ok(Some(b)),
        Decision::Unresolved(why) => Err(Box::new(Invocation::not_run(
            "this call's memory cannot be resolved on that machine",
            format!(
                "nothing was run. {why}. Pass `memory` as a size (`2G`) and it is decided at \
                 once."
            ),
        ))),
        Decision::Operator { bytes, ceiling } => {
            let q = MemoryAsk {
                command: command.to_string(),
                bytes,
                ceiling,
                machine: machine.clone(),
            };
            match grant(&q) {
                MemoryGrant::Granted => Ok(q.bytes),
                MemoryGrant::Refused(why) => Err(Box::new(Invocation::not_run(
                    "the operator refused the memory this call asked for",
                    format!(
                        "nothing was run. You asked for {} for `{}`, which is above {}. The \
                         operator said no: {why}. {}",
                        match q.bytes {
                            Some(b) => format!("{} of memory", crate::exec::human_bytes(b)),
                            None => "no memory cap".to_string(),
                        },
                        q.command,
                        q.ceiling_clause(),
                        q.ask_or_smaller(),
                    ),
                ))),
                MemoryGrant::NotAsked => Err(Box::new(Invocation::not_run(
                    "nobody could be asked for the memory this call needs",
                    format!(
                        "nothing was run. {} — and this session has no one to put that question \
                         to. {}",
                        q.summary(),
                        q.ask_or_smaller(),
                    ),
                ))),
                // Nobody refused this: the machine is what cannot hold it, so the sentence is its
                // numbers rather than a person's no.
                MemoryGrant::DoesNotFit(why) => Err(Box::new(Invocation::not_run(
                    "the memory this call asked for does not fit on that machine",
                    format!("nothing was run. {why}"),
                ))),
            }
        }
    }
}

/// How long a search may run: a `find` over a wide tree is a disk walk that starves everything
/// else on the box, and the move to the background would let it go on doing that unwatched.
pub const SEARCH_LIMIT: Duration = Duration::from_secs(60);

/// Whether this command line walks a tree with `find` or `fd`: such a call is kept in the
/// foreground and cut at [`SEARCH_LIMIT`].
pub(crate) fn walks_a_tree(command: &str) -> bool {
    letibot_code::shell::normalise(command)
        .stages
        .iter()
        .any(|st| matches!(st.program_name(), Some("find" | "gfind" | "fd" | "fdfind")))
}

/// A search's deadline: the one it asked for, never past [`SEARCH_LIMIT`].
fn search_limit(args: &Value) -> Duration {
    args.get("timeout_ms")
        .and_then(|v| v.as_u64())
        .map_or(SEARCH_LIMIT, Duration::from_millis)
        .min(SEARCH_LIMIT)
}

/// What a foreground command killed at its deadline says: one sentence, one way out. Raising the
/// timeout only makes the wait longer, so `background: true` is the only answer offered — and its
/// output is named as partial, because a cut run is not a finished one.
fn deadline_killed(body: &str, label: &str, secs: f32, search: bool) -> String {
    let deadline = if secs < 1.0 {
        format!("{:.0}ms", secs * 1000.0)
    } else {
        format!("{secs:.0}s")
    };
    if search {
        return format!(
            "{body}\n\n[`{label}`] Killed at {deadline}: a `find` or `fd` is held to that and never \
             moved to the background, because a walk of a wide tree starves the disk for everything \
             else. Its output is partial. Search a closer directory, or limit the depth \
             (`-maxdepth N`)."
        );
    }
    format!(
        "{body}\n\n[`{label}`] Killed at its {deadline} deadline — its output is partial, because \
         the run was cut and not finished. Re-run it with `background: true`, which has no \
         deadline of its own."
    )
}

/// What a job killed at its memory cap says: the numbers it died at, what its death may have
/// broken, and the ask that sizes the next run. The damage half is not decoration - a linker
/// deletes the file it was producing, so a killed build's output may not be there at all, and a
/// model that assumed "the run failed" would read the tree as though nothing had changed.
fn killed_at_cap_body(body: &str, label: &str, command: &str, clause: &str, next: &str) -> String {
    format!(
        "{body}\n\n[the kernel killed `{label}` when it reached its memory cap — {clause}]\n  \
         command: {command}\n\nIt did not crash on its own; it ran out of the memory this call was \
         given. Whatever it was writing may be partial or GONE - a compile or a link killed at its \
         cap leaves the file it was producing half-written, and a linker deletes its output. {next} \
         Or make the work smaller."
    )
}

/// The deadline this call gets, kept pure so a test need not wait out a kill. Only the model's
/// foreground run gets one: `background: true` asked for none, the operator's `!` line has no
/// clock, and with `auto_background` on, promotion at the threshold replaces the default kill.
fn deadline_for(
    asked_ms: Option<u64>,
    background: bool,
    operator: bool,
    auto_background: bool,
) -> Option<Duration> {
    if background || operator || (auto_background && asked_ms.is_none()) {
        return None;
    }
    Some(Duration::from_millis(
        asked_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(1, MAX_TIMEOUT_MS),
    ))
}

/// The name the caller gave this run, or `None` when nobody said one: `j57` is a counter, and a
/// person watching the transcript cannot tell which job is the release build. It is the agent's own
/// stated intent, never a parse of the command line, and the rule is [`crate::exec::job_name`].
fn slug_arg(args: &Value) -> Option<String> {
    let raw = args.get("slug").and_then(|v| v.as_str())?;
    crate::exec::job_name(raw)
}

/// `wake: "now" | "later"`, the optional argument on `bash` (background) and `task`.
/// Absent is the default: the daemon delivers by its own rules and a caller's `wait` holds on the
/// job. `now` is tell me the moment it ends, `later` is the model parking it (a server left running).
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
pub(crate) fn wake_arg(args: &Value) -> Result<Option<WantedNow>, Invocation> {
    match args.get("wake") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(w)) if w == "later" => Ok(Some(WantedNow::WakeLater)),
        Some(Value::String(w)) if w == "now" => Ok(Some(WantedNow::WakeNow)),
        Some(other) => Err(Invocation::failed(
            format!("`wake` is `now` or `later`, not {other}"),
            "`wake: \"now\"` delivers the completion the moment it ends, even into a running \
             turn; `wake: \"later\"` says you do not need waking for it, so the result is shown at \
             your next turn and a `wait` does not hold on it, which is what a server left running \
             wants; absent is the default. Nothing was started.",
        )),
    }
}

/// What a foreground run meets, for the schema: said from the policy, so the text names the move
/// at the threshold when it is on and the kill at the default deadline when it is off.
fn foreground_sentence(policy: &ForegroundPolicy) -> String {
    let stop = "An operator's interrupt ends a foreground command (SIGTERM, then SIGKILL after \
                3 s) and returns its output so far, marked interrupted.";
    if policy.auto_background {
        format!(
            "A foreground command with no `timeout_ms` is not killed: at {}s it is moved to the \
             background, keeps running as a job, and its completion is delivered to you. With \
             `timeout_ms` it is killed at that deadline. {stop} Use `background: true` for \
             anything you expect to take longer.",
            policy.threshold.as_secs()
        )
    } else {
        format!(
            "A foreground command is killed at `timeout_ms` (default {}s). {stop} Use \
             `background: true` for anything longer.",
            DEFAULT_TIMEOUT_MS / 1000
        )
    }
}

/// The `timeout_ms` argument's text, from the same policy as [`foreground_sentence`].
fn timeout_arg(policy: &ForegroundPolicy) -> String {
    let default = if policy.auto_background {
        format!(
            "Without it a run still going at {}s moves to the background.",
            policy.threshold.as_secs()
        )
    } else {
        format!("Defaults to {DEFAULT_TIMEOUT_MS} ms.")
    };
    format!(
        "Deadline in ms; past it the command is killed and the result says so. {default} \
         Ignored with `background: true`; a background job has no deadline of its own \
         (`job_extend` gives it one). Prefer `background: true` for work over a minute."
    )
}

/// The fixed substitutes for the policy sentences in the head schema (R602); the real numbers
/// are in [`head_context`], in the late tier.
const HEAD_FOREGROUND: &str = "The foreground deadline, the auto-background threshold and the default `memory` cap in \
     force for this session are stated in the context block after the prompt.";
const HEAD_TIMEOUT_ARG: &str = "Deadline in ms; past it the command is killed (or moved to the background, per the \
     session's policy, which is in the context block).";
const HEAD_MEMORY_ARG: &str = "Memory cap: size (`512M`, `4G`) or fraction of free memory at start (`0.25`, `25%`). \
     The default and ceiling in force are in the context block. Up to the ceiling is granted \
     at once; more, or `uncapped`, asks the operator first and does not start unless they \
     agree. The result says when killed at or near the cap.";

/// The session's bash policy, for the late tier: the same sentences the schema used to carry.
pub fn head_context(foreground: &ForegroundPolicy, memory: &MemoryPolicy) -> String {
    format!(
        "Bash in this session: {} {}\n- `timeout_ms`: {}\n- `memory`: {}",
        foreground_sentence(foreground),
        default_sentence(memory),
        timeout_arg(foreground),
        memory_arg(memory)
    )
}

/// The one bash description, with the policy sentences passed in: the schema's own for a call,
/// and the head's fixed text so every session on every box shares the bytes.
fn description_with(foreground: &str, memory: &str) -> String {
    format!(
        "Run a shell command in the session's workspace and return its output. Give `command`; \
         optional `cwd` (relative to workspace), `timeout_ms`, `slug`, `background: true`, \
         `wake`, `scope`, `memory`. {foreground} Every run is a job id: output is capped \
         inline, rest via `job_output`. A background job's completion is not waited for: \
         {} **Give `slug`** when a person should recognise the job (`release-build`): it labels \
         the transcript and jobs pane and is accepted by `job_output`, `job_kill` and \
         `job_wait`; never restate the command, and omit it for none. **Do not build your own \
         clock:** no `sleep`, `tail -f` or `until …; do sleep …` wait loop — the completion \
         arrives anyway, and a loop cannot end early or fail cleanly. Stop a job with \
         `job_kill`. Every process is in a cgroup scope: foreground dies with the turn, \
         background with the session unless you name a `scope`. Do not match processes by \
         pattern in a command (shell pkill/pgrep/wait loop): they match themselves; `job_kill` \
         and `job_wait` take a job id. In a bounded session commands run in a view rooted at \
         the workspace: an outside path is absent rather than denied, and asking again another \
         way will not reach it. Every command has a memory cap and is killed alone at it; set \
         `memory` for builds/tests (e.g. \"4G\"). **A password or token never goes through \
         this call's text or its output.** `letibot-secret ask --for \"what uses it\"` raises a \
         masked operator card and prints the value, feeding a command; local `sudo`, ssh \
         password/passphrase and git credential prompts ask the same way. **`tmux` here is the \
         SESSION's own server, not the operator's:** `TMUX_TMPDIR` is this session's, \
         `tmux ls` shows its panes, and `tmux kill-server` ends only those — the operator's \
         server is out of reach. {memory}",
        super::DELIVERED
    )
}

fn parameters_with(timeout: &str, memory: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "description": "The command line, run by /bin/sh in the workspace."},
            "cwd": {"type": "string", "description": "Directory to run in, relative to workspace root; default root."},
            "timeout_ms": {"type": "integer", "description": timeout},
            "background": {"type": "boolean", "description": "Start and return the job id at once instead of waiting. No deadline of its own: runs until it ends, `job_kill`, or the dead check (no output/CPU for `[exec] job_dead_after_seconds`, 30 min default). `job_extend` adds a deadline; `job_output` reads output; completion arrives on its own. `letibot --restart` keeps it running except in a VM. A `nohup …` line does not outlive the job; `setsid nohup …` does."},
            "wake": {"type": "string", "enum": ["now", "later"], "description": "With `background`: `later` shows the result at your next turn and `wait` does not hold on it (for a server left running); `now` wakes the moment it ends, even mid-turn. Absent: its end wakes you."},
            "slug": {"type": "string", "description": "Short job name (`release-build`): transcript/jobs-pane label, accepted by `job_output`, `job_kill` and `job_wait` instead of the id; never a restatement of the command. Omit for none."},
            "scope": {"type": "string", "description": "Scope that owns the process: `turn` (dies with turn), `session` (dies with session), or `explicit` (survives session; needs `scope_name`)."},
            "scope_name": {"type": "string", "description": "Name for an `explicit` scope, so it can be listed and ended later."},
            "memory": {"type": "string", "description": memory}
        },
        "required": ["command"]
    })
}

/// The default foreground threshold: half of [`DEFAULT_TIMEOUT_MS`], so the move or the
/// reminder comes while the call is still runnable.
pub const SLOW_FOREGROUND: Duration = Duration::from_secs(60);

/// The reminder a long foreground run owes the seat that reads its result, or `None` when it owes
/// nothing. Pure like [`deadline_for`], for the same reason. The operator's own run is exempt: its
/// stop is their own act, and the seat reading a `!` line is a person, not a model.
fn slow_foreground(elapsed: Duration, operator: bool, threshold: Duration) -> Option<&'static str> {
    if operator || elapsed < threshold {
        return None;
    }
    Some(concat!(
        "this command ran over a minute in the foreground. Raising `timeout_ms` ",
        "only makes the wait longer; a command you expect to take that long ",
        "belongs in the background — call `bash` again with `background: true`: ",
        "the job starts at once, its completion is delivered to you when it ends, ",
        "and nothing (not you, not the turn) waits for it.",
    ))
}

/// The note a FAILED command earns when its output names a path in the letibot store, and nothing
/// when it did not fail: a success that mentions the store read data there, which is allowed.
/// `store` is a parameter so a test drives it, not this box's own data dir.
fn store_note(inv: Invocation, failed: bool, store: &std::path::Path) -> Invocation {
    match (failed, crate::exec::store::fence_note(&inv.payload, store)) {
        (true, Some(note)) => inv.with_note(note),
        _ => inv,
    }
}

impl Tool for Bash {
    fn holds(&self, args: &Value) -> Option<crate::runtime::Holds> {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if walks_a_tree(command) {
            return Some(crate::runtime::Holds::Stops(search_limit(args)));
        }
        if args
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return None;
        }
        Some(
            match deadline_for(
                args.get("timeout_ms").and_then(|v| v.as_u64()),
                false,
                false,
                self.foreground.auto_background,
            ) {
                Some(d) => crate::runtime::Holds::Stops(d),
                None => crate::runtime::Holds::Background(self.foreground.threshold),
            },
        )
    }

    fn head_schema(&self) -> ToolSchema {
        // The policy in force is a session's config (R602): the head carries one fixed text and
        // the numbers ride in the late context block, so two sessions on two boxes share the
        // schema bytes and one server checkpoint.
        ToolSchema::new(
            "bash",
            description_with(HEAD_FOREGROUND, ""),
            parameters_with(HEAD_TIMEOUT_ARG, HEAD_MEMORY_ARG),
            Access::Exec,
        )
    }

    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "bash",
            description_with(
                &foreground_sentence(&self.foreground),
                &default_sentence(&self.memory),
            ),
            parameters_with(&timeout_arg(&self.foreground), &memory_arg(&self.memory)),
            // Declared as the widest thing it can do, per clause 4. Everything a
            // shell command might do is behind this one word, which is why the
            // gate is consulted on every call including the ones that only `ls`.
            Access::Exec,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "bash needs a command",
                "call `bash` again with `command` set to the shell command to run.",
            );
        };
        if command.trim().is_empty() {
            return Invocation::failed(
                "bash was given an empty command",
                "nothing was run. Give `command` a shell command line.",
            );
        }

        // A one-shot run has nobody to hand a background job to: `letibot "a question"` starts a
        // daemon of its own and exits with it, so the job would outlive the only thing that could
        // deliver its result. Refused rather than run in the foreground, and the refusal says so.
        if ctx.one_shot
            && args
                .get("background")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        {
            return Invocation::not_run(
                "this run is one-shot, so `background: true` is refused",
                "A one-shot run (`letibot \"…\"`) prints its answer and exits, and its daemon \
                 exits with it — so a job left in the background would be work nobody ever \
                 reads the result of, still running after the answer was printed. Nothing was \
                 started.\n\n\
                 Run it in the FOREGROUND instead: raise `timeout_ms` (the deadline is the \
                 kill point, and the default is two minutes), which is what a one-shot can \
                 wait for because there is nothing else for it to do. A background run is for \
                 a session that stays up — a head attached to a daemon, or a subagent of one.",
            );
        }

        // A program that wants to own the terminal is refused before it is started, and this is the
        // first thing decided, because it is a fact about the command text alone. Only where a
        // terminal is handed out, which is the operator's own run: a model's `bash` keeps its pipe.
        if ctx.tty
            && let Some(r) = terminal::wants_the_terminal(command)
        {
            return Invocation::not_run(r.why(), r.body());
        }
        // The operator's own run is theirs to spend; a model's is held to its seat.
        if self.refuse_whole_suites
            && !ctx.tty
            && let Some(r) = crate::exec::suite::whole_suite(command)
        {
            return Invocation::not_run(r.why(), r.body());
        }

        let route_notes = match self.routed(ctx, command, args) {
            Ok(n) => n,
            Err(inv) => return *inv,
        };

        // The second gate, and it is a different mechanism from the first: a
        // session whose backend cannot start processes refuses here however the
        // adjudicator answered. Same asymmetry `write` keeps.
        let Some(host) = ctx.backend.processes() else {
            return Invocation::failed(
                "this session's backend cannot start processes",
                format!(
                    "nothing was run. The backend is `{}`. There are two constructors \
                     that can run commands and they are not interchangeable. \
                     `HostBackend::confined` gives the boundary: a cgroup v2 scope \
                     that owns the process's lifetime AND project-scoped mount, PID, \
                     network and user namespaces, so a path outside the workspace is \
                     absent rather than denied. `HostBackend::executable` gives the \
                     lifetime half only — a command there reads this user's whole \
                     filesystem, sees every process, and reaches the network, because \
                     a cgroup bounds a lifetime and not a view. Either one refuses to \
                     exist rather than degrade: no delegated cgroup v2 subtree, or no \
                     usable namespaces, and the session has no exec path at all.",
                    ctx.backend.describe()
                ),
            );
        };

        // The memory cap, decided before anything starts. The operator's own run has none: they
        // are watching it, and their own acts are its stop.
        let memory = if ctx.tty {
            None
        } else {
            let machine = ctx.backend.machine_memory();
            // A build under the built-in default is refused here and not later: the cap is one a
            // compile or a link outgrows, and a job killed at it leaves what it was writing
            // partial or gone, so the diagnosis has to come instead of the damage.
            if let Some(inv) =
                refuse_a_build_under_the_default(&self.memory, command, args, &machine)
            {
                return inv;
            }
            match self.memory_for(ctx, command, args, &machine) {
                Ok(m) => m,
                Err(inv) => return *inv,
            }
        };

        // Before anything is started, because the diagnosis is only useful if it arrives instead
        // of the damage.
        let mut protected = host.protected();
        // R458 (mac1 #4227): a live `ssh` client on this box carries the operand it was given in
        // its own argv, so a `pgrep -f` over command lines matches the CLIENT - an artifact of
        // the call that started it (a `nohup` launcher lingers), not the thing being watched.
        // Only a command that reads processes pays for the scan, and the client a recorded call
        // matches is named by that call's transcript row.
        if !crate::exec::predicate::predicates(command).is_empty() {
            let mine: Vec<u32> = protected.iter().map(|p| p.pid).collect();
            let this_target = crate::exec::predicate::ssh_in(command).map(|(t, _)| t);
            let clients = crate::exec::predicate::ssh_artifacts(
                &crate::exec::procs::all(&mine),
                &ctx.ssh_calls(),
                this_target.as_deref(),
            );
            protected.extend(clients);
        }
        let verdict = crate::exec::predicate::examine(command, &protected);
        let mut notes: Vec<String> = route_notes;
        // The project's `.env` files, read before this call starts: a foreground run and the job it
        // is promoted to share one env, and a file whose mtime has not moved costs two `stat`s. A
        // line that is not a `KEY=value` is said by its LINE NUMBER and never by its content.
        notes.extend(crate::dotenv::apply(ctx.backend));
        match &verdict {
            Verdict::Refuse(h) => {
                return Invocation::failed(
                    "the command's process predicate matches the process that would \
                     run it, so it was not run",
                    refusal(command, h, ctx.seat),
                );
            }
            Verdict::Annotate(h) => notes.push(annotation(h)),
            Verdict::Clear => {}
        }

        // A tree walk is never a background job, asked for or not, and the model's own is cut at
        // the search limit. The operator's `!` run is theirs to wait on.
        let search = !ctx.tty && walks_a_tree(command);
        let asked = args
            .get("background")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // R617: the threshold counts from the PROPOSAL, not from the spawn. A call a sibling held
        // past it opens in the background rather than spend another minute in the foreground.
        let waited_past = !ctx.tty
            && self.foreground.auto_background
            && !search
            && !asked
            && ctx.queued() >= self.foreground.threshold;
        let background = (asked || waited_past) && !search;
        // The tree the shell will write into: not simply the workspace, since `cd <other-checkout>`
        // writes a repository the workspace may only contain. A background job is swept from the
        // same snapshot but read at settlement, since only the daemon's watcher sees both ends.
        let sweep = {
            let asked_cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");
            run_dir(ctx, asked_cwd)
                .and_then(|dir| {
                    // A leading `cd <dir> &&` is where the command really runs, and the shell's
                    // own `cd` is not visible anywhere else, so it decides which tree is read.
                    let dir = match crate::heredoc::leading_cd(command) {
                        Some(cd) => dir.join(cd),
                        None => dir,
                    };
                    self.tree_of(&dir)
                })
                .map(|tree| {
                    let workspace = ctx.backend.workspace_path().map(std::path::PathBuf::from);
                    Sweep::before(tree, workspace)
                })
        };
        // The caller's own name for this work, or nothing. Read here rather than derived from
        // `command` anywhere: see [`slug_arg`].
        let slug = slug_arg(args);
        // When this job's completion reaches the model. Read before anything starts, so a value
        // that is neither word refuses with nothing run.
        let wake = match wake_arg(args) {
            Ok(w) => w,
            Err(refused) => return refused,
        };
        let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or(".");
        if ctx.backend.stat(cwd).is_none() && cwd != "." {
            let (dir, entries) = super::nearest_listing(ctx.backend, cwd);
            return Invocation::failed(
                format!("no directory at `{cwd}`, so nothing was run"),
                super::render_listing(&dir, &entries, 40),
            )
            .with_note(format!(
                "`{cwd}` does not exist. The listing of `{dir}` is below; run under \
                 one of these, or drop `cwd` to run at the workspace root."
            ));
        }

        // A foreground command is temporary in the turn; a background one is not, and giving it
        // the turn scope would reap it before the next call could read it.
        let asked_scope = args.get("scope").and_then(|v| v.as_str());
        let default_scope = if background {
            ScopeKind::Session
        } else {
            ScopeKind::Turn
        };
        let scope = match asked_scope.map(ScopeKind::parse) {
            None => default_scope,
            Some(Some(k)) => k,
            Some(None) => {
                return Invocation::failed(
                    format!("`{}` is not a scope", asked_scope.unwrap_or("")),
                    "there are three and no fourth: `turn` (reaped when this turn \
                     ends), `session` (reaped when the session ends), `explicit` \
                     (survives the session, and needs `scope_name` so it can be \
                     listed and ended). Nothing was run.",
                );
            }
        };
        let scope_name = args
            .get("scope_name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if scope == ScopeKind::Explicit && scope_name.is_none() {
            return Invocation::failed(
                "an `explicit` scope must be named",
                "an explicit scope outlives this session, so an unnamed one is a \
                 process nobody can refer to in order to end it — which is the leak \
                 with an extra step. Call `bash` again with `scope_name`. Nothing \
                 was run.",
            );
        }

        // The foreground deadline IS the kill point: a command that outlives `timeout_ms` is
        // killed, not left running. [`deadline_for`] is the one place the choice is made, and the
        // operator flag it takes is the same `ctx.tty` the pty and the shell key on.
        let timeout = if search {
            Some(search_limit(args))
        } else {
            deadline_for(
                args.get("timeout_ms").and_then(|v| v.as_u64()),
                background,
                ctx.tty,
                self.foreground.auto_background,
            )
        };

        let cwd = match ctx.backend.workdir(cwd) {
            Ok(c) => c,
            Err(e) => {
                return Invocation::failed(format!("cwd `{cwd}`: {e}"), String::new());
            }
        };
        // The world their console gives this run, and only this run. The pairs go on the REQUEST,
        // because `confine` reads `req.env` to decide what to put back inside a confined view: added
        // later they would reach an unconfined child and be dropped for a confined one.
        let mut env: Vec<(String, String)> = Vec::new();
        if ctx.tty {
            env.extend(crate::exec::console::env());
        }
        // What the session's shell reported an earlier call holds, merged where the gate observes
        // one, so an `export` in one call is in the next call's environment. Before
        // `LETIBOT_COMMAND`, so the harness's own machinery name cannot be exported over.
        let observes_env = !ctx.tty && ctx.observes_shell_env();
        if observes_env {
            env.extend(ctx.shell_env_pairs());
        }
        // So a helper the command runs can say what it is running for: `letibot-askpass` puts it
        // on the password card.
        env.push(("LETIBOT_COMMAND".to_string(), command.to_string()));
        let req = SpawnRequest {
            command: command.to_string(),
            // The name the caller stated, if it stated one. It rides on the job whether or not this
            // call asked for the background: a foreground run the runtime promotes is the same
            // work, and a name that appeared only after the promotion would be a name nobody gave.
            slug,
            cwd,
            scope,
            scope_name,
            background,
            env,
            // The operator's own run meets their console; a model's does not. `ls` colours only
            // under a tty, so an operator run gets a pty and their rc file, and the model's call
            // keeps its pipe: escape codes around every name are a cost it cannot see.
            tty: ctx.tty,
            memory,
            // The trailer reports what this call exported, but only where the gate observes
            // the session's environment; a run with a terminal is the operator's own and never
            // gets one.
            env_trailer: observes_env,
        };
        let id = match host.spawn(&req) {
            Ok(id) => id,
            Err(e) => {
                return Invocation::failed(
                    "the command did not start",
                    format!("{e}\n\nNothing is running and nothing was left behind."),
                );
            }
        };

        // The deadline is armed on the HOST, and the host is what fires it: that is what stops the
        // timeout being enforced inside the thing it guards. The loop below still checks the clock,
        // because it can say how far past the deadline the run went.
        if let Some(timeout) = timeout {
            host.arm_deadline(&id, timeout);
        }

        // What this job is called, in the one spelling the tree uses: the stated name beside the id
        // the daemon minted, or the bare id when nobody named it. Read off the VIEW rather than the
        // request, because the host makes a name unique within the session.
        let view = host.job(&id);
        let slug = view
            .as_ref()
            .and_then(|v| v.slug.clone())
            .or_else(|| req.slug.clone());
        let label = crate::exec::job_label(slug.as_deref(), &id.0);

        if background {
            // Where this job's own output goes changes what the sentences below may SAY, and is
            // not a footnote: a note that argues with the line beneath it is worse than none,
            // because a model believes the line it has seen before.
            let redirected = crate::builtins::output_redirect_path(command);
            // Where the whole of it is, said at the one moment the caller learns the handle: a reader
            // told only about the 8 MiB window loses a long build's first half. Not when the command
            // redirects its own stdout, since that job's window and file are empty by construction.
            let kept = match (
                &redirected,
                view.as_ref().and_then(|v| v.output_file.clone()),
            ) {
                (None, Some(f)) => format!(
                    "  output file: {} (from byte {}) — all of it, where the window keeps 8 MiB\n",
                    f.path, f.from
                ),
                _ => String::new(),
            };
            // `Backgrounded`, not `Ok`, even though the model asked. The outcome names a fact about
            // the world that does not depend on who wanted it, and `Ok` here would make a result
            // grounding for an answer nothing has produced.
            let read_it = match &redirected {
                Some(path) => format!(
                    "Its own window stays EMPTY: stdout goes to `{path}`. `read` that file once \
                     the completion says it ended, not the window for progress."
                ),
                None => format!("{} {}", ctx.seat.look(&id.0), ctx.seat.stop_here()),
            };
            let held = crate::builtins::held_and_wait(ctx);
            let held = match held.is_empty() {
                true => String::new(),
                false => format!("\n{held}"),
            };
            // `wake: "now"` is said to the daemon here, where the handle first exists.
            if let Some(w) = wake {
                ctx.want_completion(&id.0, w);
            }
            // And the snapshot goes with the handle: the job's completion is where its writes can be
            // read, because this call returns before the command has written anything.
            ctx.watch_changes(&id.0, sweep);
            // One delivery sentence, the handle, and the way to read it ([`super::DELIVERED`]);
            // the envelope adds "STILL RUNNING".
            let mut inv = Invocation::backgrounded(
                id.0.clone(),
                Duration::ZERO,
                match asked {
                    true => Backgrounding::Asked,
                    false => Backgrounding::Promoted,
                },
                format!(
                    "{read_it}{}{held}",
                    crate::builtins::todo::attach_now(ctx, "job", &id.0)
                ),
                // The label carries both handles, and `job_*` take either half; the envelope
                // says it is running in the background.
                format!(
                    "started `{label}` (pid {}).\n{kept}  scope: {} — {}\n\n{} {}",
                    view.as_ref().map(|v| v.pid).unwrap_or(0),
                    scope.as_str(),
                    scope.reaped_when(),
                    super::DELIVERED,
                    super::NO_POLL,
                ),
            );
            for n in notes {
                inv = inv.with_note(n);
            }
            if waited_past {
                inv = inv.with_note(format!(
                    "this call was held {:.0}s after the model proposed it, before it began - past \
                     the {}s foreground threshold - so it opened in the background instead of \
                     holding the turn again.",
                    ctx.queued().as_secs_f32(),
                    self.foreground.threshold.as_secs()
                ));
            }
            return inv;
        }

        // Foreground. Progress reports WORK DONE (bytes produced) and never "still alive": a liveness
        // indicator that moves when nothing has happened measures the wrong thing. The operator's run
        // is handed to the daemon before it is waited on, which is what makes `!send` work.
        let answerable = (ctx.tty && ctx.operator_runs_wired())
            .then(|| host.job_handle(&id).map(|j| j.stdin()))
            .flatten()
            .filter(|s| s.is_open());
        if let Some(stdin) = &answerable {
            ctx.operator_run(OperatorRun::Answerable {
                job: &id.0,
                command,
                stdin: stdin.clone(),
            });
        }
        let waited_from = std::time::Instant::now();
        // A turn-scoped run is the turn's and ends with a stop; a longer scope was a choice to
        // keep it, so a stop ends only the wait. The operator's own run is stopped by their console.
        let on_stop = match scope {
            _ if ctx.tty => None,
            ScopeKind::Turn => Some(OnStop::Kill),
            kept => Some(OnStop::Leave(kept)),
        };
        // A search is not moved at the threshold: its deadline is the end of it.
        let policy = ForegroundPolicy {
            auto_background: self.foreground.auto_background && !search,
            ..self.foreground
        };
        let foreground = wait_with_progress(ctx, host, &id, timeout, policy, on_stop);
        // The run is over, so whatever card was up for it comes down: after the wait and before every
        // branch below, because a state, a promotion and a deadline all mean this tool is no longer
        // waiting, and a card that outlived its command would be a person answering nothing.
        if answerable.is_some() {
            ctx.operator_run(OperatorRun::Ended { job: &id.0 });
        }
        // What this call's shell holds, observed now that it has settled: the next call's
        // adjudication and its spawn read the same list. A run still going (a promotion) reports
        // with the wait that ends it; a killed one reports nothing, which is the honest no.
        if let Foreground::State(s) = &foreground
            && !s.is_running()
            && let Some(report) = host.job(&id).and_then(|v| v.env_report)
        {
            ctx.observe_shell_env(&report);
        }

        let Ok(out) = host.output(&id, 0, usize::MAX) else {
            return Invocation::failed(
                format!("`{id}` started but its output could not be read"),
                "this is a harness defect, not a command failure. The process is in \
                 its scope and will be reaped with it.",
            );
        };
        let full = out.text();
        let (body, capped) = tail_lines(&full, MAX_INLINE_LINES, MAX_INLINE_BYTES);

        // Absence must be legible: a path the mount namespace does not contain gives a bare `ENOENT`,
        // which a model reads as the file does not exist. Scanned over the WHOLE capture, because a
        // path in the dropped head is the one whose diagnosis got lost, and nothing here stats.
        for n in host.absence_notes(&full) {
            notes.push(n);
        }
        // Two refusals inside the wide seat read as the user's own mistake and are the boundary's:
        // `ssh` calling a file not yours, and a shared build cache. Each names its cause and the
        // remedy, because the workaround the last session reached for turned host-key checking off.
        if let Some(n) = crate::exec::confine::seat_ownership_note(&full) {
            notes.push(n);
        }
        let outside = host.outside_paths(&full);
        // The other half: a path bound in READ-ONLY is absent from nowhere,
        // and a write to it is refused instead. Both are questions for the operator.
        let refused_writes = host.refused_write_paths(&full);
        let launcher_failed = host.launcher_failure(&full);

        // A person moved it mid-flight (Ctrl+B). The outcome is `Backgrounded` with the operator
        // named, not a deadline kill: the command is still running, and the handle is the way back.
        if let Foreground::Promoted(p) = foreground {
            // The call was blocked on this command, so its result is one the model is waiting
            // for: delivered the moment it ends, never held for a break.
            ctx.want_completion(&id.0, WantedNow::Awaited);
            // A promotion is a backgrounding, so the redirect rule is this one's too: the same
            // sentence must not tell its reader to open a window that will stay empty.
            let next = match crate::builtins::output_redirect_path(command) {
                Some(path) => format!(
                    "Its own window will be EMPTY: the command sends stdout to `{path}` — read that file with `read` when the completion tells you it ended."
                ),
                None => format!("{} {}", ctx.seat.look(&id.0), ctx.seat.stop_here()),
            } + &crate::builtins::todo::attach_now(ctx, "job", &id.0);
            // Said once, here, the only moment the caller learns the file.
            let file_line = match &p.output_file {
                Some(f) => format!(
                    "  output file: {} (from byte {}) — all of it, where the window keeps 8 MiB\n",
                    f.path, f.from
                ),
                None => String::new(),
            };
            let mut inv = Invocation::backgrounded(
                id.0.clone(),
                p.ran_for,
                p.how.clone(),
                &next,
                // Who moved it is the envelope's `how:`; the command is the call's own.
                format!(
                    "{}[running on as `{label}`]\n{file_line}  owned by: {} — {}\n\n{} {}\n",
                    match body.trim_end() {
                        "" => String::new(),
                        b => format!("{b}\n\n"),
                    },
                    p.to,
                    p.to.kind.reaped_when(),
                    super::DELIVERED,
                    super::NO_POLL,
                ),
            );
            if !p.complete() {
                inv = inv.with_note(format!(
                    "the promotion is PARTIAL. {} Those processes are still reaped \
                     when this turn ends; the rest outlive it.",
                    p.summary()
                ));
            }
            if capped || !out.complete() {
                inv = inv.with_note(format!(
                    "output was capped inline at {MAX_INLINE_BYTES} bytes / \
                     {MAX_INLINE_LINES} lines, keeping the TAIL. {} To see the rest, {}",
                    out.denominator(&id, &label),
                    ctx.seat.look(&id.0)
                ));
            }
            for n in notes {
                inv = inv.with_note(n);
            }
            // The run is still going, so its writes are the completion's to read: the snapshot taken
            // before the spawn is what the settlement reads.
            ctx.watch_changes(&id.0, sweep);
            return inv;
        }

        let (state, stopped) = match foreground {
            Foreground::State(s) => (s, None),
            Foreground::Interrupted(st) => (
                host.job(&id).map(|v| v.state).unwrap_or(JobState::Running),
                Some(st),
            ),
            Foreground::Promoted(_) => unreachable!("handled above"),
        };
        // What the kernel counted for this job's memory, read at its settle.
        let job = host.job_handle(&id);
        let used = job.as_ref().and_then(|j| j.memory_used());
        let killed_at_cap = used.is_some_and(|u| u.killed_at_cap());
        let mut inv = match &state {
            _ if let Some(st) = &stopped => interrupted(&body, &label, &id, st, ctx.seat),
            // The deadline: the command outlived `timeout_ms`, so it is killed and not promoted.
            // The second way it arrives here is the host's watchdog having already ended the run,
            // settled as `Killed` with the deadline's own reason; both render the same sentence.
            JobState::Killed { by } if by == crate::exec::DEADLINE_KILL => {
                // `Some` by construction: the watchdog settles `DEADLINE_KILL` only for a deadline
                // it was armed with, and nothing arms one when [`deadline_for`] said `None`.
                let reaped = host.kill_job(&id);
                let mut inv = Invocation::timed_out(deadline_killed(
                    &body,
                    &label,
                    timeout.map(|t| t.as_secs_f32()).unwrap_or(0.0),
                    search,
                ));
                if let Err(e) = &reaped {
                    inv = inv.with_note(format!("the kill did not complete: {e}"));
                }
                inv
            }
            JobState::Running => match timeout {
                Some(timeout) => {
                    let reaped = host.kill_job(&id);
                    let mut inv = Invocation::timed_out(deadline_killed(
                        &body,
                        &label,
                        timeout.as_secs_f32(),
                        search,
                    ));
                    if let Err(e) = &reaped {
                        inv = inv.with_note(format!("the kill did not complete: {e}"));
                    }
                    inv
                }
                // No deadline was armed, so this is not a timeout and the run is not stopped: a
                // `Running` with no deadline is a fact about this daemon, and killing here would
                // end a person's run by no clock.
                None => Invocation::failed(
                    format!("`{label}` is still running"),
                    format!(
                        "{body}\n\n[the wait for `{label}` ended while it was still running \
                         — no deadline applies to it, so it was NOT stopped]\n  \
                         command: {command}\n\nIt is the operator's own run: their console has its \
                         output, their own acts are its stop. {}",
                        ctx.seat.look(&id.0)
                    ),
                ),
            },
            JobState::NotScoped => Invocation::failed(
                format!("`{label}` could not join its scope, so the command was NOT run"),
                format!(
                    "{body}\n\nThe wrapper failed to put the process in its cgroup and \
                     refused to exec rather than start a process nothing would reap. \
                     Nothing ran."
                ),
            ),
            // Checked before the exit code is read as an answer, because that is
            // exactly the reading it must not get.
            _ if launcher_failed.is_some() => Invocation::failed(
                format!(
                    "`{label}`'s boundary did not come up, so nothing can be concluded from its exit"
                ),
                format!(
                    "{body}\n\n{}\n\nThis is `not_run` in substance: the confinement is \
                     the thing that failed, and running the command without it is not \
                     an available outcome.",
                    launcher_failed.clone().unwrap_or_default()
                ),
            ),
            // Killed at its memory cap, checked before the exit code is read as the command's answer,
            // because `[exit 137]` is not one. A run that exited 0 with a process killed inside it
            // keeps its own answer, and the note below says what was killed.
            s if killed_at_cap && !matches!(s, JobState::Exited { code: 0 }) => {
                let u = used.expect("killed_at_cap reads it");
                Invocation::failed(
                    format!("`{label}` was killed at its memory cap"),
                    killed_at_cap_body(
                        &body,
                        &label,
                        command,
                        &u.clause(),
                        &match u.cap {
                            Some(cap) => crate::exec::memory::ask_after_kill(
                                cap,
                                ctx.backend.machine_memory().numbers().as_ref(),
                            ),
                            None => "It ran uncapped, so the kill was not a cap's.".into(),
                        },
                    ),
                )
            }
            JobState::Exited { code: 0 } => Invocation::ok(body),
            // A non-zero exit is the COMMAND's answer, not a harness failure, and it
            // is `ok` with the code stated. Reporting it as `failed` would make a
            // `grep` that found nothing indistinguishable from a broken tool.
            JobState::Exited { code } => Invocation::ok(format!(
                "{body}\n\n[exit {code}] the command ran and exited non-zero. That is \
                 the command's answer, not a harness failure."
            )),
            other => Invocation::failed(
                format!("`{label}` {}", other.word()),
                format!("{body}\n\nThe process did not exit on its own."),
            ),
        };

        // The numbers behind the clause, for the tool call's metrics row.
        if let Some(u) = job.as_deref().and_then(|j| j.memory_used()) {
            crate::exec::scope::note_memory(u);
        }
        if !ctx.tty
            && let Some(note) = job.as_deref().and_then(|j| {
                let mut said = self
                    .uncapped_said
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                memory_note(j, &mut said)
            })
        {
            inv = inv.with_note(note);
        }

        // A run that spent over a minute in the foreground says so on its way out, appended to the
        // result the model reads. Skipped for the two deadline arms, whose payloads already say
        // "re-run it in the background", and for a promotion, whose body says it was moved.
        let deadline_answered = matches!(
            &state,
            JobState::Killed { by, .. } if by == crate::exec::DEADLINE_KILL
        ) || (matches!(&state, JobState::Running) && timeout.is_some())
            || stopped.is_some();
        if let Some(note) =
            slow_foreground(waited_from.elapsed(), ctx.tty, self.foreground.threshold)
            && !deadline_answered
        {
            inv = inv.with_note(note);
        }

        // And what it changed: the sweep taken before the run, attached to the result now.
        if let Some(sweep) = &sweep {
            let files = ctx.files;
            let writes_with = ctx.writes_with;
            attach_changes(
                &mut inv,
                command,
                sweep,
                files,
                writes_with,
                &|path, bytes| ctx.wrote(path, bytes),
            );
            if sweep.base.skipped > 0
                && !self
                    .snapshot_budget_said
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
            {
                inv = inv.with_note(format!(
                    "{} file(s) were already modified and beyond the snapshot budget, so a \
                     change to one of them is not reported",
                    sweep.base.skipped
                ));
            }
        }

        // A host's placement root is the reaper's space, and a session that makes a tree there by
        // hand has to hear it now: measured, three such trees lost `build` dirs holding 35G of
        // objects and nothing had said the root was not scratch.
        let mut touched: Vec<std::path::PathBuf> = Vec::new();
        if let Some(dir) = args.get("cwd").and_then(|v| v.as_str()) {
            touched.push(std::path::PathBuf::from(crate::remote::expand_root(dir)));
        }
        for word in command.split_whitespace() {
            if word.starts_with('/') || word.starts_with('~') {
                touched.push(std::path::PathBuf::from(crate::remote::expand_root(
                    word.trim_matches(['"', '\'', ';']),
                )));
            }
        }
        if !touched.is_empty()
            && let Some(note) = crate::remote::placement_root_note(
                self.placement_roots
                    .get_or_init(|| crate::remote::Hosts::load().roots()),
                &touched,
            )
        {
            inv = inv.with_note(note);
        }

        // Clause 5's half of the bargain: the cap is stated with its denominator
        // and the way to the rest is a call, not advice.
        if capped || !out.complete() {
            inv = inv.with_note(format!(
                "output was capped inline at {MAX_INLINE_BYTES} bytes / \
                 {MAX_INLINE_LINES} lines, keeping the TAIL. {} To see the rest, {}",
                out.denominator(&id, &label),
                match ctx.seat.job_output {
                    true => format!(
                        "call `job_output` with job=\"{id}\" — and `offset` if you want a \
                         different window."
                    ),
                    false => ctx.seat.look(&id.0),
                }
            ));
        }
        for n in notes {
            inv = inv.with_note(n);
        }
        // A command's view does not hold the letibot store, so a failure that names a path in it
        // is the fence and not a typo: say which tools do reach it, before the next `cat`.
        let failed = !matches!(
            inv.outcome,
            letibot_transcript::ToolOutcome::Ok
                | letibot_transcript::ToolOutcome::Backgrounded { .. }
        ) || matches!(state, JobState::Exited { code } if code != 0);
        inv = store_note(inv, failed, &crate::lifecycle::data_dir());
        if let Some(note) = crate::exec::store::split_note(command, &crate::lifecycle::data_dir()) {
            inv = inv.with_note(note);
        }
        // Carried to the runtime, which is the layer that holds the gate and can
        // therefore ASK about widening the view. The tool only reports what the
        // boundary told it.
        inv.needs_in_view = outside
            .into_iter()
            .map(crate::view::ViewAsk::read)
            .chain(refused_writes.into_iter().map(crate::view::ViewAsk::write))
            .collect();
        inv
    }
}

/// How a foreground wait ended: the command's own state, or a head's Ctrl+B moving
/// it to the background mid-flight.
#[allow(clippy::large_enum_variant)] // one Promotion per move; boxing it buys nothing
enum Foreground {
    State(JobState),
    /// A person moved the command to the background from a head. The promotion is
    /// the record; the job is still running and recoverable.
    Promoted(Promotion),
    /// The operator stopped the turn while the command ran.
    Interrupted(Stopped),
}

/// What a stop does to the run [`wait_with_progress`] is waiting on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnStop {
    Kill,
    /// The caller gave the run this scope, which outlives the turn: the stop ends the wait only.
    Leave(ScopeKind),
}

/// What the stop did.
enum Stopped {
    Killed(Result<crate::exec::Reaping, crate::exec::ExecError>),
    Left(ScopeKind),
    /// The OPERATOR stopped their own `!` run (Esc at a head): how it ended after the interrupt,
    /// and the SIGKILL when the grace was needed - `Err` being a kill that did not complete.
    Operator {
        state: JobState,
        kill: Option<Result<crate::exec::Reaping, crate::exec::ExecError>>,
    },
}

/// Who a stop's kill is recorded as, in [`JobState::Killed`].
pub const INTERRUPT_KILL: &str = "the operator's interrupt";

/// Who the SIGKILL after the OPERATOR's own stop of their `!` run is recorded as, in
/// [`JobState::Killed`]: the same person and a different act, so the row can say which.
pub const OPERATOR_INTERRUPT_KILL: &str = "the operator's Esc";

/// Between SIGTERM and the cgroup kill: opencode's grace, long enough for a program to flush.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// Between the SIGINT of an operator's own stop and the SIGKILL. Shorter than a turn's
/// [`STOP_GRACE`]: the person is at the head asking for the run to end, and nothing is flushed
/// that they asked to keep.
const OPERATOR_GRACE: Duration = Duration::from_secs(2);

/// SIGTERM to the run's processes, [`STOP_GRACE`] for them to go, then the `job_kill` path, which
/// SIGKILLs whatever is left in the cgroup and records the reaping.
fn stop_run(
    host: &dyn ProcessHost,
    id: &crate::exec::JobId,
) -> Result<crate::exec::Reaping, crate::exec::ExecError> {
    let pids = host.job_pids(id).unwrap_or_default();
    for pid in &pids {
        // SAFETY: a pid read from this job's own cgroup a moment ago; the cgroup holds only the
        // run's processes, never this daemon or its ancestors.
        unsafe {
            libc::kill(*pid as libc::pid_t, libc::SIGTERM);
        }
    }
    if !pids.is_empty() {
        let _ = host.wait_job(id, STOP_GRACE);
    }
    host.kill_job_as(id, INTERRUPT_KILL)
}

/// The rest of Ctrl+C on the operator's own run, when a head asked for it
/// ([`ExecBackend::run_interrupt_requested`]): the interrupt character has already gone down the
/// run's terminal from the thread that read the frame, which is the half that reaches a `! sudo`'s
/// root processes. This is the other half - SIGINT to whatever is in the cgroup, [`OPERATOR_GRACE`]
/// for it to go, and the SIGKILL - and the record of how the run ended, for the row. `None` when
/// nobody asked, or when the ask named another job: one that is gone, and nobody's to take.
fn operator_stop(
    ctx: &InvokeCtx<'_>,
    host: &dyn ProcessHost,
    id: &crate::exec::JobId,
) -> Option<Stopped> {
    // A head names the operator's run by its job, and the model's run by its call.
    let call = format!("call:{}", ctx.call_id());
    ctx.backend
        .run_interrupt_requested()
        .filter(|job| job == &id.0 || *job == call)?;
    for pid in host.job_pids(id).unwrap_or_default() {
        // SAFETY: a pid read from this job's own cgroup a moment ago; the cgroup holds only the
        // run's processes, never this daemon or its ancestors. A pid this user cannot signal - a
        // `sudo`'s - refuses and the terminal's character is what reaches it.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGINT);
        }
    }
    let _ = host.wait_job(id, OPERATOR_GRACE);
    let ended = host.job(id).map(|v| v.state).unwrap_or(JobState::Dead);
    if ended.is_running() {
        let kill = host.kill_job_as(id, OPERATOR_INTERRUPT_KILL);
        let state = host.job(id).map(|v| v.state).unwrap_or(ended);
        return Some(Stopped::Operator {
            state,
            kill: Some(kill),
        });
    }
    Some(Stopped::Operator {
        state: ended,
        kill: None,
    })
}

/// The result of a run the operator's stop reached: the output so far and what became of the run.
/// `seat` is what this session holds, so a sentence naming the verb that reads or ends the job is
/// said only where the verb is (R513).
fn interrupted(
    body: &str,
    label: &str,
    id: &crate::exec::JobId,
    st: &Stopped,
    seat: crate::runtime::Seat,
) -> Invocation {
    let what = match st {
        Stopped::Killed(Ok(_)) => format!(
            "[interrupted] the operator stopped the turn, so `{label}` was ended: SIGTERM, then \
             SIGKILL to its cgroup after {}s. The output above is what it wrote before the stop.",
            STOP_GRACE.as_secs()
        ),
        Stopped::Killed(Err(e)) => format!(
            "[interrupted] the operator stopped the turn and `{label}` was to be ended, but the \
             kill did not complete: {e}. {}",
            seat.stop(&id.0)
        ),
        Stopped::Left(scope) => format!(
            "[interrupted] the operator stopped the turn. `{label}` runs in the `{}` scope it \
             was given, so it was NOT killed. {}",
            scope.as_str(),
            seat.look(&id.0)
        ),
        // The operator's own stop of their own run, in the words the head's Esc stands for. The
        // ending rides the reason too, because the reason is the line a folded card shows: the
        // exit or the signal is on the row without unfolding the payload.
        Stopped::Operator { state, kill } => {
            let (ending, how) = match (state, kill) {
                (JobState::Exited { code: 0 }, _) => {
                    return Invocation::ok(format!(
                        "{body}\n\n[your interrupt arrived as `{label}` finished: exit 0. Nothing was cut \
                         short.]"
                    ));
                }
                (JobState::Signalled { signal }, None) => (
                    format!("ended on signal {signal}"),
                    format!(
                        "[interrupted] the operator stopped `{label}` — the interrupt character on its \
                         terminal and SIGINT to its processes — and it ended on signal {signal}. The \
                         output above is what it wrote before the stop."
                    ),
                ),
                (JobState::Exited { code }, None) => (
                    format!("exited {code} on the interrupt"),
                    format!(
                        "[interrupted] the operator stopped `{label}` — the interrupt character on its \
                         terminal and SIGINT to its processes — and it exited {code} on it. The output \
                         above is what it wrote before the stop."
                    ),
                ),
                (_, Some(Ok(_))) => (
                    format!("SIGKILLed after {}s", OPERATOR_GRACE.as_secs()),
                    format!(
                        "[interrupted] the operator stopped `{label}`: the interrupt character on its \
                         terminal and SIGINT to its processes, then SIGKILL to its cgroup after {}s, \
                         because it did not go on the interrupt alone. The output above is what it wrote \
                         before the stop.",
                        OPERATOR_GRACE.as_secs()
                    ),
                ),
                (state, Some(Err(e))) => (
                    state.word(),
                    format!(
                        "[interrupted] the operator stopped `{label}` and it was to be SIGKILLed after \
                         {}s, but the kill did not complete: {e}. It is {} now. {}",
                        OPERATOR_GRACE.as_secs(),
                        state.word(),
                        seat.stop(&id.0)
                    ),
                ),
                // Any other ending the host recorded between the interrupt and this read: said as
                // the host's own word for it rather than guessed at.
                (state, _) => (
                    state.word(),
                    format!(
                        "[interrupted] the operator stopped `{label}` — the interrupt character on its \
                         terminal and SIGINT to its processes — and the host records it as {}. The output \
                         above is what it wrote before the stop.",
                        state.word()
                    ),
                ),
            };
            return Invocation::failed(
                format!("`{label}` was interrupted — {ending}"),
                format!("{body}\n\n{how}"),
            );
        }
    };
    Invocation::failed(
        format!("`{label}` was interrupted"),
        format!("{body}\n\n{what}"),
    )
}

/// What has already been said about this run, so one question is one card and one inability is one
/// sentence. A blocked run stays blocked and an unreadable one stays unreadable, so a loop that
/// reported either every tick would put a hundred identical lines on the screen for one fact.
#[derive(Default)]
struct Told {
    /// What the last card was about. Keyed on the pair (bytes produced, the line shown) and not on
    /// the line alone: a program that asks the same question twice after saying something in
    /// between has asked twice, and the second ask is a second thing to answer.
    raised: Option<(u64, Option<String>)>,
    /// The reading the beat before took. The card is raised only from one that has stood still
    /// since then: the capture trails the pipe, so the beat a block is first seen on can hold
    /// nothing of what the program already wrote, or half a line of it.
    seen: Option<(u64, Option<String>)>,
    /// Whether the daemon has already said this run is slow. Once per run: the
    /// condition does not un-cross, and a line every 500 ms for one fact is the
    /// liveness signal this loop refuses to be.
    slow: bool,
    /// Whether the daemon has already said it cannot tell whether this run is waiting. Once
    /// per run: it is a disclosure about a condition, and the condition does not change while
    /// the run lasts.
    unreadable: bool,
}

impl Told {
    /// Whether a card may be raised from this beat's reading: only from one that is the beat
    /// before's, because the capture trails the pipe and nothing revises a card once it is up,
    /// and never from the one the last card was about.
    fn speaks_now(&mut self, reading: &(u64, Option<String>)) -> bool {
        let stood_still = self.seen.as_ref() == Some(reading);
        self.seen = Some(reading.clone());
        if !stood_still || self.raised.as_ref() == Some(reading) {
            return false;
        }
        self.raised = Some(reading.clone());
        true
    }
}

/// Wait, emitting progress that measures work rather than a heartbeat, and honour a head's Ctrl+B by
/// promoting the command mid-flight. `timeout` of `None` is no deadline, so the loop ends only on the
/// run's own state; it also asks, once a beat, whether the run is waiting for an answer.
fn wait_with_progress(
    ctx: &mut InvokeCtx<'_>,
    host: &dyn ProcessHost,
    id: &crate::exec::JobId,
    timeout: Option<Duration>,
    policy: ForegroundPolicy,
    on_stop: Option<OnStop>,
) -> Foreground {
    let started = std::time::Instant::now();
    let step = Duration::from_millis(500);
    let mut last_reported = 0u64;
    let mut told = Told::default();
    loop {
        // A head asked to move this to the background. Honour it here, on the
        // worker's own poll, because the worker is the thing that is blocked and
        // the signal arrived on the hub's promote channel rather than its queue.
        if let Some(identity) = ctx.backend.promote_requested() {
            let promoted = host.promote(
                id,
                ScopeKind::Session,
                None,
                Backgrounding::Operator { identity },
            );
            // Whether the move succeeded or not, it is the answer to the request:
            // the failure path is reported, not retried into a second promotion.
            return match promoted {
                Ok(p) => Foreground::Promoted(p),
                Err(_) => Foreground::State(JobState::Running),
            };
        }
        // The operator asked for THIS run to stop (Esc at a head). Checked every beat, and again
        // where the wake arrives below: the request is recorded before the interrupt character is
        // written, so a run that ended on that character wakes this loop to find it already here.
        if let Some(st) = operator_stop(ctx, host, id) {
            return Foreground::Interrupted(st);
        }
        // A queued stop, checked each beat so the run ends within one tick of it.
        if let Some(on) = on_stop
            && ctx.backend.interrupt_requested()
            && host.job(id).is_some_and(|v| v.state.is_running())
        {
            return Foreground::Interrupted(match on {
                OnStop::Kill => Stopped::Killed(stop_run(host, id)),
                OnStop::Leave(scope) => Stopped::Left(scope),
            });
        }
        // Past the threshold the runtime moves the call exactly as Ctrl+O would, unless it is
        // the operator's own run.
        if policy.auto_background
            && !ctx.tty
            && started.elapsed() >= policy.threshold
            && host.job(id).is_some_and(|v| v.state.is_running())
        {
            return match host.promote(id, ScopeKind::Session, None, Backgrounding::Promoted) {
                Ok(p) => Foreground::Promoted(p),
                Err(_) => Foreground::State(JobState::Running),
            };
        }
        let left = timeout.map(|t| t.saturating_sub(started.elapsed()));
        if left == Some(Duration::ZERO) {
            break;
        }
        let tick = left.map_or(step, |l| step.min(l));
        match host.wait_job(id, tick) {
            Ok(Waited::Happened { state: Some(s), .. }) => {
                // Before the state is read as the run's own answer: the operator's stop may be what
                // ended it, and its SIGINT is older than this wake.
                if let Some(st) = operator_stop(ctx, host, id) {
                    return Foreground::Interrupted(st);
                }
                return Foreground::State(s);
            }
            Ok(_) => {}
            Err(_) => break,
        }
        if let Some(v) = host.job(id) {
            // Only when the number MOVED. A progress event that repeats an
            // unchanged count is the liveness signal this is not supposed to be.
            if v.produced != last_reported {
                last_reported = v.produced;
                ctx.progress(format!(
                    "`{id}`: {} bytes of output after {:.1}s",
                    v.produced,
                    v.elapsed.as_secs_f32()
                ));
            }
            ask_if_waiting(ctx, host, id, &v, &mut told);
        }
        // Past a minute in the foreground, say so once, in this loop's own register: the decision is
        // [`slow_foreground`]'s and the boundary is [`SLOW_FOREGROUND`]'s. This is the operator's
        // live line; the model's copy is appended to the call's result by [`Bash::invoke`].
        if !told.slow && slow_foreground(started.elapsed(), ctx.tty, policy.threshold).is_some() {
            told.slow = true;
            ctx.progress(format!(
                "`{id}`: {:.0}s in the foreground and still running — this is what \
                 `background: true` is for (Ctrl+O moves it there now)",
                started.elapsed().as_secs_f32()
            ));
        }
    }
    Foreground::State(host.job(id).map(|v| v.state).unwrap_or(JobState::Running))
}

/// How long a run must have written nothing before it is read as waiting. The poll above is half a
/// second, so this is one beat: too short and a program between two lines of a slow build looks like
/// a question, too long and a person waits for a card the program has blocked on for a second.
const QUIET: Duration = Duration::from_millis(250);

/// Is this run waiting for an answer, and if so, tell the daemon.
/// Three conditions: alive, quiet for a beat (the card's condition, and only the card's), and a
/// process of the run blocked reading the stdin this daemon holds. No byte of the output is read.
fn ask_if_waiting(
    ctx: &mut InvokeCtx<'_>,
    host: &dyn ProcessHost,
    id: &crate::exec::JobId,
    v: &crate::exec::JobView,
    told: &mut Told,
) {
    // A runtime nobody wired has no card to raise, and the read below is a whole ring of
    // output: skipped rather than paid for.
    if !ctx.operator_runs_wired() || !v.state.is_running() {
        return;
    }
    let quiet = match v.since_last_output {
        Some(d) => d >= QUIET,
        None => v.elapsed >= QUIET,
    };
    // The device is OURS, and that comparison is what keeps a `grep` blocked on `ls`'s pipe in
    // `! ls | grep foo` from looking like a program waiting for a line: the run's fd 0 is its own
    // terminal, and [`Stdin::input_end`] is the name the kernel gives both sides.
    let handle = host.job_handle(id);
    let ours = handle.as_ref().and_then(|j| j.stdin().input_end());
    let verdict = match host.job_pids(id) {
        // Its scope is empty: the last process exited and the settlement has not landed yet.
        Some(pids) if pids.is_empty() => return,
        pids => crate::exec::ask::waiting_for_an_answer(&pids.unwrap_or_default(), ours.as_ref()),
    };
    // A run that ended during the read is not asking, whatever the read could not see.
    if handle.as_ref().is_some_and(|j| !j.state().is_running()) {
        return;
    }
    // And nothing has been typed at it for a beat: a program just answered is blocked reading its
    // terminal again within microseconds, so without this the card would be raised about a question
    // the person answered a moment ago. `None` is never written to, the quietest case there is.
    const ANSWERED: Duration = Duration::from_millis(1500);
    let just_answered = handle
        .as_ref()
        .and_then(|j| j.stdin().since_last_input())
        .is_some_and(|d| d < ANSWERED);
    match verdict {
        // The signal was read, and it says yes, and the card still needs both beats: a card claims
        // some process of this run is blocked reading the answer we hold, and a run still drawing is
        // genuinely not blocked. A program between two lines of a slow build is not asking anything.
        crate::exec::ask::Waiting::Yes if quiet && !just_answered => {}
        // The signal was read and it says yes, but the run is still writing or was just
        // answered: not a card.
        crate::exec::ask::Waiting::Yes => return,
        // The signal was read, and it says no: every process of the run was looked at and none is
        // reading our pipe. Nothing to say.
        crate::exec::ask::Waiting::No => return,
        // The signal could not be read, which is not the card's kind of fact: it is the absence of a
        // reading, a fact about permissions rather than about the clock, and exactly as true at a
        // 100 ms write interval. One sentence, once per run, naming which of the two facts it is.
        crate::exec::ask::Waiting::Unreadable => {
            if !told.unreadable {
                told.unreadable = true;
                ctx.operator_run(OperatorRun::Unreadable { job: &id.0, quiet });
            }
            return;
        }
    }
    // The last line, and only to show. Bounded by the ring: the question is at the end of what a
    // program wrote, so a program that wrote a megabyte before asking has its answer in the last few
    // kilobytes.
    const SHOW_BYTES: u64 = 4096;
    let shown = host
        .output(
            id,
            v.produced.saturating_sub(SHOW_BYTES),
            SHOW_BYTES as usize,
        )
        .ok()
        .and_then(|s| crate::exec::ask::last_line(&s.text()));
    let reading = (v.produced, shown);
    if !told.speaks_now(&reading) {
        return;
    }
    ctx.operator_run(OperatorRun::Waiting {
        job: &id.0,
        question: reading.1.as_deref(),
    });
}

#[cfg(test)]
mod tests;
