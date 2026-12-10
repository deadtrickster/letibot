//! `monitor`: declare, renew or retire a condition watched across turns.
//! One tool with an `action` rather than three, because a role's seats are fixed; the
//! listing lives in `job_list`. No argument is a pattern, so nothing can match its own waiter.

use std::time::Duration;

use serde_json::Value;

use crate::exec::monitor::{
    CommandCondition, CommandProbe, CustomWatch, DEFAULT_TTL, Fired, MAX_TTL, MonitorError,
    PortState, TimerCondition, UNTIL_EVERY, UNTIL_EVERY_MIN, Watch,
};
use crate::exec::placed;
use crate::exec::{JobId, ProcessHost, ScopeId, ScopeKind};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

pub struct Monitor;

fn no_process_host(ctx: &InvokeCtx<'_>) -> Invocation {
    Invocation::failed(
        "this session's backend cannot start processes, so it has nothing to watch",
        format!(
            "the backend is `{}`. This is not a claim that there is nothing \
             happening — there is no scope tree to own a monitor, and a monitor \
             without an owner is the leak monitors are scoped to prevent. A session \
             that runs commands is opened with `HostBackend::executable`.",
            ctx.backend.describe()
        ),
    )
}

/// A `pid` or `process` watch resolves against the machine the session's tools run on (R452):
/// this box's `/proc` on the local fast path, and the placed machine's through its backend on a
/// placement. The refusal R447 owed for a host the backend cannot reach - naming the host, and
/// "Nothing was declared" - is what an `Err` from [`placed`] still turns into, per arm.
fn unreachable(host: &str, why: String, kind: &str) -> Invocation {
    Invocation::failed(
        format!("monitor could not read the process table of {host}"),
        format!(
            "could not read the process table of {host}: {why}. Nothing was declared for the `{kind}` watch."
        ),
    )
}

/// The placement has no process host to poll the machine with: a watch declared over pids that
/// nothing could ever re-read would never fire and never end but by TTL, and the refusal says
/// so rather than declaring it.
fn unpollable(host: &str, kind: &str) -> Invocation {
    Invocation::failed(
        format!("a `{kind}` monitor cannot be routed to {host}"),
        format!(
            "this session's backend placed the session on {host} but has no process host to \
             poll that machine with, so there is nothing that could watch a process leave. \
             Nothing was declared."
        ),
    )
}

impl Tool for Monitor {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "monitor",
            "Watch one condition ACROSS turns and be told when it fires — unlike \
             `job_wait`, which blocks inside this turn. Give `name` (yours, and only \
             one monitor may hold a name at a time) and exactly one of: `job` (a job \
             leaving the running state), `scope` (a cgroup emptying), `path` (a file \
             or directory appearing, vanishing, or changing size or modification \
             time), `port` (a loopback TCP port becoming listenable, or with \
             `port_state: \"closed\"`, stopping), `timer_ms` (a timer), `command` (a \
             command exiting — a health check, not a place to run work; with `until: true` \
             it is re-run until it exits 0, every `every_s` seconds), `pid` (a \
             process, by pid — resolved to its start time now, so a reused pid is not \
             it) or `process` (every process of this user whose command line contains \
             the string, found ONCE now — this daemon, its ancestors and its protected \
             processes are removed before matching, so it cannot find itself — and \
             then watched by pid and start time until all are gone; `pkill` lists the \
             same set) or `github` (a pull request or issue, through the operator's `gh`: \
             closed, merged, its checks finishing, a review, a new comment, or CodeRabbit's \
             review). Optionally `owner` to say which scope reaps it (`turn`, \
             `session` — the default — or a named scope that already exists), \
             `ttl_ms`, which is capped, and `repeat`; `action: \"renew\"` extends it \
             and `action: \"retire\"` ends it. On a placed session `pid` and `process` watch that machine's processes, resolved and polled there. Or `plugin` — a condition a layer answers \
             (`{\"plugin\": \"coderabbit\", \"args\": {\"pr\": \"o/r#24\"}}`), whose look, \
             interval and firing are the layer's. `job_list` shows every monitor, who \
             declared it, how long it has left, and for the ones that ended, which of \
             the four endings it was and why.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "What to call this monitor. One monitor may hold a name at a time; a second under the same name is refused, not replaced."},
                    "action": {"type": "string", "description": "`watch` (the default) declares it, `renew` extends its ttl, `retire` ends it."},
                    "job": {"type": "string", "description": "Watch this job id leave the running state."},
                    "scope": {"type": "string", "description": "Watch this scope's cgroup empty: `turn`, `session`, or a named scope."},
                    "path": {"type": "string", "description": "Watch this path, relative to the workspace, appear, vanish, or change size or modification time."},
                    "port": {"type": "integer", "description": "Watch this TCP port on the loopback interface. There is no host argument; it is always this machine."},
                    "port_state": {"type": "string", "description": "`listening` (the default) fires when something starts listening; `closed` fires when nothing is."},
                    "timer_ms": {"type": "integer", "description": "Watch a timer: fire after this many milliseconds. With repeat, it fires every interval."},
                    "pid": {"type": "integer", "description": "Watch one process leave, by pid. Resolved to (pid, start time) now; this daemon and its ancestors are refused. On a placed session the pid is that machine's, resolved and polled there."},
                    "process": {"type": "string", "description": "Watch every process of this user whose command line contains this string leave. Found once, now, never including this daemon or its ancestors; then watched by handle. Fires when all are gone. On a placed session the string matches that machine's processes, and the watch polls that machine."},
                    "command": {"type": "string", "description": "Watch a command: it runs ONCE, and the news is that it exited — whatever the code, and nothing polls it again. A health check, not a place to run work. The line runs through a shell (`sh -c`), so loops, pipes and quotes work, with THIS session's PATH and environment, so a bare `ssh` is the binary your `bash` would run. This call probes it for two seconds: a line that could not run at all fails HERE with its exit code and stderr tail. A line that has already exited by then is over, so its exit is not news — for a condition that is not true YET (`ssh host 'test -f X'`, a lock, a file a job will write) give `until: true` instead."},
                    "until": {"type": "boolean", "description": "`command` only. `true` re-runs the line until it exits 0 — every `every_s` seconds, for as long as this monitor's ttl holds — and fires on that exit 0. A non-zero exit is then \"not yet\", not a failure; a 126/127 (the program is not there) ends the watch as broken, because no later attempt changes that. Without it the line runs once."},
                    "every_s": {"type": "integer", "description": "How often an `until: true` command is re-run, in seconds: 20 by default, no less than 5, because every attempt is a process (and a remote check a connection). Says nothing without `until`."},
                    "github": {"type": "object", "description": "Watch a GitHub pull request or issue through the operator's `gh`: {\"url\": \"https://github.com/OWNER/REPO/pull/N\", \"until\": \"closed\"|\"merged\"|\"checks\"|\"review\"|\"comment\"|\"coderabbit\"} (or `repo` with `pr`/`issue` instead of `url`); `until` may be a list — ONE watch per pull request, one look, for all of them: a second watch on the same one is refused — optionally `every_s` (how often it looks, default 90, at least 30). A review, comment or CodeRabbit pass counts only after the watch is armed; a state already true (merged, checks done) fires at once. Lives a day by default, up to a week; with `repeat` it fires again for the next one (the next push's checks, the next review).", "properties": {"url": {"type": "string"}, "repo": {"type": "string"}, "pr": {"type": "integer"}, "issue": {"type": "integer"}, "until": {"anyOf": [{"type": "string", "enum": ["closed", "merged", "checks", "review", "comment", "coderabbit"]}, {"type": "array", "items": {"type": "string", "enum": ["closed", "merged", "checks", "review", "comment", "coderabbit"]}}]}, "every_s": {"type": "integer"}}},
                    "plugin": {"type": "string", "description": "Watch a condition a plugin layer answers: the name after `condition_` in its export (a layer exporting `condition_coderabbit` is armed with `\"plugin\": \"coderabbit\"`). `args` is handed to its hook, and the layer decides what to look at, how often, and what a firing is — see the `plugin_hooks` tool for the contract."},
                    "args": {"type": "object", "description": "plugin: the arguments the condition's hook is handed, in its own vocabulary, e.g. {\"pr\": \"o/r#24\"}."},
                    "owner": {"type": "string", "description": "Which scope reaps this monitor: `turn`, `session` (the default), or the name of a scope that already exists."},
                    "ttl_ms": {"type": "integer", "description": "How long it watches before it expires without firing. Capped; a larger value is refused rather than quietly reduced."},
                    "repeat": {"type": "boolean", "description": "Continuous rather than one-shot: after it fires it re-arms and keeps watching for the next occurrence (a path changing again, a port flapping, a timer on an interval). A one-shot monitor settles the first time its condition is met."}
                },
                "required": ["name"]
            }),
            // It creates a resource that outlives the turn, and with an `explicit` owner the
            // session: the widest thing this tool can do. Not `Network` - `port` has no host
            // argument, so a loopback check cannot become an arbitrary reach.
            Access::Exec,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(host) = ctx.backend.processes() else {
            return no_process_host(ctx);
        };
        let Some(monitors) = host.monitors() else {
            // An honest absence, not an empty list. `None` here means this host
            // cannot watch anything, which is a different answer from "nothing is
            // being watched" and must not be rendered as it.
            return Invocation::not_run(
                "this session's process host has no monitor mechanism",
                "nothing was declared. This is not a claim that there is nothing to \
                 watch — there is nowhere to put a watcher.",
            );
        };
        let Some(name) = args.get("name").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "monitor needs a name",
                "call `monitor` again with `name` set. The name is how you renew or \
                 retire it later, and it is what makes one waiter per name \
                 enforceable — an unnamed watcher is one nobody can end.",
            );
        };
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("watch");

        match action {
            "retire" => {
                let Some(f) = monitors.retire(name, "the model") else {
                    return unknown_monitor(host, name);
                };
                // This rendered "it had retired by the model after 30s left",
                // and "It never fired" was false of a repeat monitor that had.
                let age = match &f.fired {
                    Fired::Cancelled { after, .. } => format!(" after {:.0}s", after.as_secs_f32()),
                    _ => String::new(),
                };
                return Invocation::ok(format!("retired `{name}` (watching {}){age}.", f.watch));
            }
            "renew" => {
                // A watch with a cap of its own (GitHub's) renews within it, and to its default.
                let own = monitors
                    .get(name)
                    .map(|m| m.watch.max_ttl())
                    .unwrap_or(MAX_TTL);
                let (default, cap) = if own > MAX_TTL {
                    (crate::exec::github::GITHUB_DEFAULT_TTL, own)
                } else {
                    (DEFAULT_TTL, MAX_TTL)
                };
                let ttl = match ttl_within(args, default, cap) {
                    Ok(t) => t,
                    Err(inv) => return *inv,
                };
                return match monitors.renew(name, ttl) {
                    Ok(m) => Invocation::ok(format!(
                        "renewed `{name}` for {:.0}s. It is still watching {}, and it \
                         has not fired.",
                        ttl.as_secs_f32(),
                        m.watch.describe()
                    )),
                    Err(e) => {
                        Invocation::failed(format!("`{name}` was not renewed"), e.to_string())
                    }
                };
            }
            "watch" => {}
            other => {
                return Invocation::failed(
                    format!("`{other}` is not a monitor action"),
                    "there are three and no fourth: `watch` declares one, `renew` \
                     extends its ttl, `retire` ends it. Nothing was done.",
                );
            }
        }

        // --- declare -------------------------------------------------------

        // The ttl is settled AFTER the watch, because a plugin condition's cap comes out of
        // the answer that arms it (the `max_ttl_s`): a watch for a review that takes days is
        // capped by the plugin's own word, inside the tree's own week.
        let asked: Vec<&str> = [
            "job", "scope", "path", "port", "timer_ms", "command", "pid", "process", "github",
            "plugin",
        ]
        .into_iter()
        .filter(|k| args.get(*k).is_some())
        .collect();
        if asked.len() != 1 {
            return Invocation::failed(
                if asked.is_empty() {
                    "monitor needs something to watch".to_string()
                } else {
                    format!(
                        "monitor takes one condition, and {} were given",
                        asked.len()
                    )
                },
                "give exactly one of `job` (a job id), `scope` (a cgroup), `path` (a \
                 file or directory), `port` (a loopback TCP port), `timer_ms` (a \
                 timer), `command` (a command whose exit is the condition), `pid` (a \
                 process by pid), `process` (processes found by a string in their \
                 command line, once, never this daemon), `github` (a pull request or issue) or \
                 `plugin` (a condition a layer answers: the name of its `condition_<name>`). \
                 Nothing was declared.",
            );
        }

        let mut notes: Vec<String> = Vec::new();
        let mut job_handle = None;
        // What a plugin condition said its own cap is, when the watch is one.
        let mut plugin_cap: Option<Duration> = None;
        // R511: every problem the call has, refused together. One refusal per try made a model
        // pay a turn to learn the ttl was over the cap after it had already fixed its command.
        let mut problems: Vec<(String, String)> = Vec::new();
        // Whether this call armed an `until: true` command watch, which is the only thing
        // `until`/`every_s` mean anything to.
        let mut until_arm = false;
        let watch = if let Some(id) = args.get("job").and_then(|v| v.as_str()) {
            let jid = JobId(id.to_string());
            // Resolved to a live handle here, so a monitor can never be declared
            // against an id that does not exist - and so the refusal is clause 1's
            // listing rather than a monitor that watches nothing forever.
            let Some(h) = host.job_handle(&jid) else {
                return super::jobs::unknown_job(&host.jobs(), id);
            };
            job_handle = Some(h);
            Watch::Job(jid)
        } else if let Some(s) = args.get("scope").and_then(|v| v.as_str()) {
            let Some(sid) = super::jobs::resolve_scope(host, s) else {
                return super::jobs::unknown_scope(host, s);
            };
            Watch::Scope(sid)
        } else if let Some(p) = args.get("path").and_then(|v| v.as_str()) {
            // Checked lexically rather than by stat: a path monitor exists for a path that
            // does not exist yet, so stat-based containment would refuse exactly that case.
            // R489: a relative path resolves against the session's WORKING DIRECTORY, not
            // the backend's root. An unconfined session's root is `/` - what it may reach -
            // and its workspace is the cwd, where it works; joined onto the root a watch is
            // over `/rel/file`, which nothing ever writes, so it never fires (mac1 #4421).
            let root = ctx
                .backend
                .workspace_path()
                .map(std::path::PathBuf::from)
                .or_else(|| host.workspace().map(std::path::PathBuf::from));
            let Some(root) = root else {
                return Invocation::not_run(
                    "this session's process host does not know where its workspace is",
                    "nothing was declared, because a relative path cannot be resolved \
                     against a root nobody named.",
                );
            };
            if !inside(p) {
                return Invocation::failed(
                    format!("`{p}` leaves this session's workspace"),
                    format!(
                        "nothing was declared. The workspace is `{}`, and a monitor \
                         watching outside it would be this session leaving a watcher \
                         somewhere it cannot account for. Give a path relative to the \
                         workspace root.",
                        root.display()
                    ),
                );
            }
            Watch::Path(root.join(p.trim_start_matches("./")))
        } else if let Some(ms) = args.get("timer_ms").and_then(|v| v.as_u64()) {
            if ms == 0 {
                return Invocation::failed(
                    "`timer_ms` must be positive",
                    "give a positive number of milliseconds. Nothing was declared.",
                );
            }
            Watch::Custom(CustomWatch(TimerCondition::after(
                std::time::Duration::from_millis(ms),
            )))
        } else if let Some(pid) = args.get("pid").and_then(|v| v.as_u64()) {
            let pid = u32::try_from(pid).unwrap_or(u32::MAX);
            // R452: the watch is over a process of the machine the session's tools run on.
            // On a placement the pid is resolved through that machine's backend and polled
            // through its process host; the local fast path is unchanged. The daemon's
            // self-and-ancestors check is the local path's: the process that evaluates your
            // calls is on THIS box, and a watch over a remote pid cannot watch it - a remote
            // pid is a number on that machine, and only that machine's table says what it is.
            if let Some(h) = ctx.backend.host_label() {
                let Some(poller) = ctx.backend.processes_arc() else {
                    return unpollable(&h, "pid");
                };
                let p = match placed::read(ctx.backend, pid) {
                    Ok(Some(p)) if p.state != 'Z' => p,
                    Ok(Some(_)) => {
                        return Invocation::failed(
                            format!("pid {pid} on {h} is a zombie"),
                            "it has exited and its parent has not reaped it, so it is not \
                             running and there is nothing to watch leave. Nothing was declared.",
                        );
                    }
                    Ok(None) => {
                        return Invocation::failed(
                            format!("no process {pid} on {h}"),
                            "it is not running (or not yours to read) on that machine, so \
                             there is nothing to watch leave. Nothing was declared.",
                        );
                    }
                    Err(why) => return unreachable(&h, why, "pid"),
                };
                let what = format!("pid {pid} on {h} ({})", p.cmdline);
                Watch::Custom(CustomWatch(placed::PlacedProcessCondition::over(
                    poller,
                    vec![(pid, p.start)],
                    what,
                )))
            } else {
                if crate::exec::procs::self_and_ancestors().contains(&pid) {
                    return Invocation::failed(
                        format!("pid {pid} is this daemon or an ancestor of it"),
                        "watching the process that evaluates your calls for its own exit is \
                         not a condition; nothing was declared.",
                    );
                }
                let Some(p) = crate::exec::procs::read(pid).filter(|p| p.state != 'Z') else {
                    return Invocation::failed(
                        format!("no process {pid}"),
                        "it is not running (or not yours to read), so there is nothing to watch \
                         leave. Nothing was declared.",
                    );
                };
                let what = format!("pid {pid} ({})", p.cmdline);
                Watch::Custom(CustomWatch(crate::exec::procs::ProcessCondition::over(
                    vec![p],
                    what,
                )))
            }
        } else if let Some(pat) = args.get("process").and_then(|v| v.as_str()) {
            let pat = pat.trim();
            if pat.is_empty() {
                return Invocation::failed(
                    "`process` was empty",
                    "give a string. Nothing was declared.",
                );
            }
            // R452, as the pid arm: on a placement the pattern is matched against the placed
            // machine's table, through its backend, and the watch polls that machine. The
            // daemon's protected set is not consulted there - it names processes of the
            // daemon's box, and a remote match against it would be a claim about the wrong
            // machine.
            if let Some(h) = ctx.backend.host_label() {
                let Some(poller) = ctx.backend.processes_arc() else {
                    return unpollable(&h, "process");
                };
                let found = match placed::table(ctx.backend) {
                    Ok(all) => crate::exec::procs::matching(&all, pat),
                    Err(why) => return unreachable(&h, why, "process"),
                };
                if found.is_empty() {
                    return Invocation::failed(
                        format!("no process of this user on {h} matches `{pat}`"),
                        "pid 1, zombies and another user's processes are never matched there. \
                         A monitor over nothing would fire at once and read as news, so \
                         nothing was declared. `pkill` with the same pattern lists what this \
                         would have watched.",
                    );
                }
                notes.push(format!(
                    "watching {} process(es) found now on {h} for `{pat}`, by pid and age: {}. \
                     A process that starts later and would match is NOT watched — the pattern \
                     was used once, to find these.",
                    found.len(),
                    found
                        .iter()
                        .map(|p| p.line())
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
                let what = format!("`{pat}` on {h} ({} found)", found.len());
                Watch::Custom(CustomWatch(placed::PlacedProcessCondition::over(
                    poller,
                    found.iter().map(|p| (p.pid, p.start)).collect(),
                    what,
                )))
            } else {
                // Resolved ONCE, here. The pattern never reaches the poller.
                let protected: Vec<u32> = host.protected().into_iter().map(|p| p.pid).collect();
                let found = crate::exec::procs::find(pat, &protected);
                if found.is_empty() {
                    return Invocation::failed(
                        format!("no process of this user matches `{pat}`"),
                        "not counting this daemon, its ancestors and what it protects, which are \
                         never matched. A monitor over nothing would fire at once and read as \
                         news, so nothing was declared. `pkill` with the same pattern lists what \
                         this would have watched.",
                    );
                }
                notes.push(format!(
                    "watching {} process(es) found now for `{pat}`, by pid and start time: {}. A \
                     process that starts later and would match is NOT watched — the pattern \
                     was used once, to find these.",
                    found.len(),
                    found
                        .iter()
                        .map(|p| p.line())
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
                let what = format!("`{pat}` ({} found)", found.len());
                Watch::Custom(CustomWatch(crate::exec::procs::ProcessCondition::over(
                    found, what,
                )))
            }
        } else if let Some(g) = args.get("github") {
            let w = match github_watch(g) {
                Ok(w) => w,
                Err(inv) => return *inv,
            };
            // One watch per pull request: a second is refused, and the refusal is the one call
            // that watches all of it, so three conditions cost one look rather than three.
            if let Some(inv) = already_watched(monitors, &w, name, args) {
                return inv;
            }
            w
        } else if let Some(p) = args.get("plugin").and_then(|v| v.as_str()) {
            // A condition a layer answers. `PluginCondition::arm` asks the hook once with no
            // look, so a plugin that traps is a refusal here rather than a monitor that
            // explodes on its first poll; the look, interval and firing are the layer's.
            let Some(conditions) = monitors.plugin_conditions() else {
                return Invocation::failed(
                    "this session cannot arm a plugin condition",
                    "the daemon wires the plugin stack into its monitors when it opens a session \
                     it serves; this one has none, so `plugin {\"action\":\"stack\"}` would list \
                     nothing either. Nothing was declared.",
                );
            };
            let watch_args = args.get("args").cloned().unwrap_or(Value::Null);
            match conditions.arm(p, watch_args) {
                Ok(armed) => {
                    plugin_cap = armed.condition.max_ttl();
                    if let Some(note) = armed.note {
                        notes.push(note);
                    }
                    Watch::Custom(CustomWatch(armed.condition))
                }
                Err(why) => return Invocation::failed(why.why, why.detail),
            }
        } else if let Some(cmd) = args.get("command").and_then(|v| v.as_str()) {
            if cmd.trim().is_empty() {
                return Invocation::failed(
                    "`command` was empty",
                    "give a command. Nothing was declared.",
                );
            }
            // R511: `until: true` re-runs the line until it exits 0 - the shape a condition that
            // is not true YET needs (`ssh host 'test -f X'`), which the one-shot shape refuses
            // because its exit has already happened. `every_s` is how often, and it means nothing
            // without `until`.
            let until = match args.get("until") {
                None => false,
                Some(v) => match v.as_bool() {
                    Some(b) => b,
                    None => {
                        problems.push((
                            format!("`until: {v}` is not true or false"),
                            "`until` is a boolean: `true` re-runs the line until it exits 0, and \
                             leaving it out runs the line once. Nothing was declared."
                                .to_string(),
                        ));
                        false
                    }
                },
            };
            let mut every = UNTIL_EVERY;
            if let Some(v) = args.get("every_s") {
                match v.as_u64() {
                    Some(s) if until && s < UNTIL_EVERY_MIN.as_secs() => problems.push((
                        format!("`every_s: {s}` is faster than a command watch may re-run"),
                        format!(
                            "the shortest interval is {}s: every attempt is a process, and a \
                             remote one is a connection. Nothing was declared.",
                            UNTIL_EVERY_MIN.as_secs()
                        ),
                    )),
                    Some(s) => every = Duration::from_secs(s.max(1)),
                    None => problems.push((
                        format!("`every_s: {v}` is not a number of seconds"),
                        "give `every_s` as a whole number of seconds. Nothing was declared."
                            .to_string(),
                    )),
                }
            }
            until_arm = until;
            // R458: the line runs through a shell, the way a `bash` call's line does, so a
            // loop, a pipe or a quote is a line and not an argv whose first word is a
            // program name - `while ssh …; do …; done` was split on whitespace and `while`
            // was exec'd, which is ENOENT. The gate already reads this arg as shell text
            // (`AdjudicatedGate::baseline_for`), so nothing changes at the gate.
            let argv = vec!["sh".to_string(), "-c".to_string(), cmd.to_string()];
            // The seat's `PATH` and the pairs every command of this session carries, not
            // the daemon's own environment: a watch that says `ssh` must resolve the same
            // binary a `bash` call of this session would, or it answers about a different
            // machine.
            let cond = match until {
                true => CommandCondition::until_zero_in(argv, host.command_env(), every),
                false => CommandCondition::any_in(argv, host.command_env()),
            };
            // R458: the declaring call probes the child for two seconds. A line that is already
            // dead - could not start, a shell's 126/127, or (one-shot) any non-zero exit - fails
            // HERE, with its exit code and the tail of its stderr, instead of being accepted and
            // dying between turns as a broken watch nobody hears from. At a restart that failing
            // declare is what makes the notice say "NOT re-armed" rather than "re-armed" for a
            // monitor that never started.
            const PROBE: Duration = Duration::from_secs(2);
            match cond.probe_start(PROBE) {
                Ok(CommandProbe::Running) => {}
                Ok(CommandProbe::ExitedZero) => notes.push(
                    "the line had already exited 0 when this call probed it, so this watch fires \
                     on its first look — that is not a change, it is the state as it was when you \
                     declared the watch."
                        .to_string(),
                ),
                Ok(CommandProbe::SaidNotYet(code)) => notes.push(format!(
                    "the line exited {} when this call probed it, and that is not a failure here: \
                     `until: true` reads a non-zero exit as \"not yet\" and re-runs the line every \
                     {:.0}s until it exits 0. It fires on that exit 0, not before.",
                    code.map_or_else(|| "by a signal".to_string(), |n| n.to_string()),
                    every.as_secs_f32()
                )),
                Err(why) => {
                    // The `why` leads the payload, because a restart's notice reads the
                    // payload's first line as the reason a monitor was NOT re-armed: the
                    // exit code has to reach that sentence, not stay on the outcome.
                    let detail = if until {
                        format!(
                            "{why}. Nothing was declared. `until: true` re-runs the line until it \
                             exits 0, but a line that cannot run at all will not start succeeding: \
                             126 and 127 are the shell saying the program is not there. Fix the \
                             line — it runs with this session's own PATH, so a bare `ssh` is the \
                             binary a `bash` call would run."
                        )
                    } else {
                        format!(
                            "{why}. Nothing was declared. A `command` monitor runs the line ONCE \
                             and its exit is the news: nothing polls it, so a line that has already \
                             exited by the time this call returns has nothing left to watch. For a \
                             condition that is not true yet (`test -f X` on another machine, a \
                             lock, a file a job will write) say so and it is re-run — add \
                             `\"until\": true` to this same call, and the line is run again every \
                             {}s (or `every_s`) until it exits 0, for as long as the monitor lives. \
                             To wait inside one `bash` call instead — which blocks that call — \
                             write the loop yourself:\n  {}",
                            UNTIL_EVERY.as_secs(),
                            until_loop(cmd)
                        )
                    };
                    problems.push((format!("the monitor's command failed: {why}"), detail));
                }
            }
            Watch::Custom(CustomWatch(cond))
        } else {
            let Some(port) = args.get("port").and_then(|v| v.as_u64()) else {
                return Invocation::failed(
                    "`port` must be a number",
                    "give the TCP port as an integer. Nothing was declared.",
                );
            };
            if port == 0 || port > 65_535 {
                return Invocation::failed(
                    format!("{port} is not a TCP port"),
                    "ports are 1–65535. Nothing was declared.",
                );
            }
            let want = match args.get("port_state").and_then(|v| v.as_str()) {
                None => PortState::Listening,
                Some(s) => match PortState::parse(s) {
                    Some(w) => w,
                    None => {
                        return Invocation::failed(
                            format!("`{s}` is not a port state"),
                            "there are two: `listening` (something is accepting \
                             connections) and `closed` (nothing is). Nothing was \
                             declared.",
                        );
                    }
                },
            };
            Watch::Port {
                port: port as u16,
                want,
            }
        };

        // R511: `until` and `every_s` pace a `command` line and nothing else - a path, a port
        // or a job watch is already polled. Refused here rather than ignored, so a call that
        // meant to re-run something learns it armed a one-shot.
        if !until_arm {
            let given: Vec<&str> = ["until", "every_s"]
                .into_iter()
                .filter(|k| args.get(*k).is_some())
                .collect();
            if !given.is_empty() {
                problems.push((
                    format!(
                        "`{}` says nothing here, because this call is not a `command` watch",
                        given.join("`/`")
                    ),
                    "`until: true` re-runs a `command` line until it exits 0, and `every_s` \
                     is how often. The other watches are already polled - a path, a port, a \
                     job, a process - so neither word has anything to say to them. Add \
                     `command` (with `until`) if that is what was meant. Nothing was declared."
                        .to_string(),
                ));
            }
        }

        // An owner, and the default is the session.
        let owner_arg = args.get("owner").and_then(|v| v.as_str());
        let owner = match owner_arg {
            None => match host.scope_for(ScopeKind::Session, None) {
                Ok(s) => s,
                Err(e) => return Invocation::failed("the monitor has no owner", e.to_string()),
            },
            Some(o) => match super::jobs::resolve_scope(host, o) {
                Some(s) => s,
                // An owner must be a scope that already exists: one that could mint its own
                // `explicit` scope would outlive the session with nothing having created it.
                None => return super::jobs::unknown_scope(host, o),
            },
        };

        // Clause 1 before the declaration: a port already in the wanted state would fire on
        // the first tick and the model would read that as news. The harness can see it, the
        // model cannot.
        if let Watch::Port { port, want } = &watch {
            let now = crate::exec::host::port_is_listening(*port);
            if (now && *want == PortState::Listening) || (!now && *want == PortState::Closed) {
                notes.push(format!(
                    "port {port} is ALREADY {}, so this monitor fires on its first \
                     look. That is not news about a change — it is the state as it \
                     was when you declared the watch.",
                    want.as_str()
                ));
            }
            // What the harness knows that the model cannot: which pid holds it.
            if let Some(pid) = crate::exec::host::listener_pid(*port)
                && let Some(p) = host.protected().into_iter().find(|p| p.pid == pid)
            {
                notes.push(format!(
                    "port {port} is held by pid {pid}, which this harness manages: \
                     {}. Watching it is fine; stopping it is not something this \
                     session does.",
                    p.why
                ));
            }
        }

        let declared_by = format!("turn {}", ctx.turn_id());
        // The ttl, now that the watch is known. A plugin condition's own cap (`max_ttl_s` in
        // the answer that armed it) governs its watch, and a `github` watch keeps its days; every
        // other condition keeps the monitors' ordinary hour.
        let ttl = match if let Some(cap) = plugin_cap {
            ttl_within(args, cap, cap)
        } else if args.get("github").is_some() {
            ttl_within(
                args,
                crate::exec::github::GITHUB_DEFAULT_TTL,
                crate::exec::github::GITHUB_MAX_TTL,
            )
        } else {
            ttl_of(args)
        } {
            Ok(t) => t,
            Err(inv) => {
                problems.push(taken(*inv));
                // Never used: the refusal below returns before anything is declared. A number
                // rather than an `Option` so the ttl this call settles is the one it declares.
                DEFAULT_TTL
            }
        };
        // R511: one refusal carrying every problem, not one per try. A call whose command is
        // already over AND whose ttl is past the cap used to name the command alone, and the
        // second refusal cost a whole turn to find.
        if !problems.is_empty() {
            return not_declared(problems);
        }
        let repeat = args
            .get("repeat")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        match monitors.declare(
            name,
            owner.clone(),
            watch.clone(),
            job_handle,
            &declared_by,
            ttl,
            repeat,
        ) {
            Ok(m) => {
                let mut inv = Invocation::ok(format!(
                    "`{name}` is watching {}.\n  owner:   {} — {}\n  ttl:     {:.0}s\n  \
                     declared by: {declared_by}\n\nIt watches BETWEEN turns and does \
                     not block this one. `job_list` shows it, and shows why it fired \
                     once it has. It ends in exactly one of four ways: it fires, its \
                     ttl passes without firing, you retire it, or `{}` ends and takes \
                     it. Renew it with action=\"renew\" if its reason outlasts the \
                     ttl.",
                    m.watch.describe(),
                    owner,
                    owner.kind.reaped_when(),
                    ttl.as_secs_f32(),
                    owner,
                ));
                for n in notes {
                    inv = inv.with_note(n);
                }
                inv
            }
            Err(e) if matches!(*e, MonitorError::NameTaken { .. }) => {
                Invocation::failed(format!("`{name}` is taken"), e.to_string())
            }
            Err(e) => Invocation::failed(format!("`{name}` was not declared"), e.to_string()),
        }
    }
}

/// One problem of a call that was not declared: the headline, then the body. `reason` is what a
/// restart's notice reads as the reason a monitor was NOT re-armed, so it is kept first.
fn taken(inv: Invocation) -> (String, String) {
    match inv.outcome {
        letibot_transcript::ToolOutcome::Failed { reason } => (reason, inv.payload),
        _ => (
            "the monitor had a problem that is not a refusal".to_string(),
            inv.payload,
        ),
    }
}

/// R511: the refusal that reports EVERY problem the call had, not the first one reached. Three
/// turns used to buy three refusals — the command, then `until` on a watch that is not one, then
/// the ttl — and a model that fixes one at a time never learns the others exist.
fn not_declared(problems: Vec<(String, String)>) -> Invocation {
    if let [(why, detail)] = problems.as_slice() {
        // The old shape exactly, because the first line is what a restart's notice quotes.
        return Invocation::failed(why.clone(), format!("{why}. {detail}"));
    }
    let reason = format!(
        "the monitor was not declared, and {} problems are named below",
        problems.len()
    );
    let mut payload = format!("{reason}. Nothing was declared.\n");
    for (i, (why, detail)) in problems.iter().enumerate() {
        payload.push_str(&format!("\n{}. {why}.\n   {detail}\n", i + 1));
    }
    Invocation::failed(reason, payload)
}

/// The caller's own line as the `until` loop that waits for it, for a refusal that has just said
/// a `command` watch runs the line once (R511). A line carrying a `;` or a newline would close
/// `until`'s list early, so it is quoted into a shell of its own.
fn until_loop(cmd: &str) -> String {
    let cmd = cmd.trim();
    let pause = UNTIL_EVERY.as_secs();
    if cmd.contains(';') || cmd.contains('\n') {
        format!(
            "until sh -c '{}'; do sleep {pause}; done",
            cmd.replace('\'', "'\\''")
        )
    } else {
        format!("until {cmd}; do sleep {pause}; done")
    }
}

/// Whether a relative path stays inside the workspace, decided lexically like
/// [`crate::runtime::GateCall::path_is_inside`]: it has to be answerable about a path
/// that does not exist, which is what a path monitor is for.
fn inside(path: &str) -> bool {
    if path.starts_with('/') {
        return false;
    }
    let mut depth: i32 = 0;
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => depth += 1,
        }
    }
    depth > 0
}

/// The refusal of a second watch on a pull request already watched - naming the watch that
/// has it, and the one `monitor` call that covers both its conditions and these.
fn already_watched(
    monitors: &crate::exec::monitor::Monitors,
    w: &Watch,
    name: &str,
    args: &Value,
) -> Option<Invocation> {
    let (target, mine) = w.github()?;
    let (held, theirs) = monitors.list().into_iter().find_map(|m| {
        let (t, theirs) = m.watch.github()?;
        (t == target && m.name != name).then(|| (m.name.clone(), theirs))
    })?;
    let mut all: Vec<String> = theirs.clone();
    for u in &mine {
        if !all.contains(u) {
            all.push(u.clone());
        }
    }
    let mut github = args.get("github").cloned().unwrap_or_default();
    github["until"] = serde_json::json!(all);
    let arm = serde_json::json!({"name": held, "github": github, "repeat": true});
    let retire = serde_json::json!({"name": held, "action": "retire"});
    Some(Invocation::failed(
        format!(
            "`{target}` is already watched, by `{held}` ({}) — nothing was declared",
            theirs.join(", ")
        ),
        format!(
            "one watch serves several conditions with one look, so a pull request gets one \
             watch. To watch {} together: retire `{held}` with `monitor {retire}`, then arm \
             `monitor {arm}`. Or leave `{held}` as it is.",
            all.join(", ")
        ),
    ))
}

/// A `github` watch, read - `{"url": "https://github.com/o/r/pull/12", "until": "checks"}`, or
/// `repo` with `pr` or `issue` in place of the URL; `every_s` how often to look. See
/// `exec::github`.
fn github_watch(g: &Value) -> Result<Watch, Box<Invocation>> {
    use crate::exec::github::{EVERY, EVERY_MIN, GithubCondition, Target, Until};
    const SHAPE: &str = "give `github` as {\"url\": \"https://github.com/OWNER/REPO/pull/N\", \
                         \"until\": \"…\"} (an issue URL works too), or {\"repo\": \"OWNER/REPO\", \
                         \"pr\": N} / {\"repo\": …, \"issue\": N} with `until`. `until` is one of, \
                         or a list of, `closed`, `merged`, `checks`, `review`, `comment`, \
                         `coderabbit`. Nothing was declared.";
    let target = if let Some(url) = g.get("url").and_then(|u| u.as_str()) {
        Target::from_url(url).ok_or_else(|| {
            Box::new(Invocation::failed(
                format!("`{url}` is not a pull request or issue URL"),
                SHAPE,
            ))
        })?
    } else {
        let repo = g.get("repo").and_then(|r| r.as_str()).unwrap_or("").trim();
        let (number, pr) = match (
            g.get("pr").and_then(|n| n.as_u64()),
            g.get("issue").and_then(|n| n.as_u64()),
        ) {
            (Some(n), None) => (n, true),
            (None, Some(n)) => (n, false),
            _ => {
                return Err(Box::new(Invocation::failed(
                    "`github` needs one of `pr` or `issue`",
                    SHAPE,
                )));
            }
        };
        if repo.split('/').filter(|p| !p.is_empty()).count() != 2 {
            return Err(Box::new(Invocation::failed(
                format!("`{repo}` is not OWNER/REPO"),
                SHAPE,
            )));
        }
        Target {
            repo: repo.to_string(),
            number,
            pr,
        }
    };
    // One `until`, or several: one look at a pull request answers all of them, so a
    // `["checks", "review", "closed"]` is one watch and one `gh` call rather than three.
    let words: Vec<&str> = match g.get("until") {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str()).collect(),
        _ => Vec::new(),
    };
    let mut untils: Vec<Until> = Vec::new();
    for w in &words {
        let Some(u) = Until::parse(w) else {
            return Err(Box::new(Invocation::failed(
                format!("`{w}` is not something a GitHub watch waits for"),
                SHAPE,
            )));
        };
        if !untils.contains(&u) {
            untils.push(u);
        }
    }
    if untils.is_empty() {
        return Err(Box::new(Invocation::failed(
            "`github` needs `until`",
            SHAPE,
        )));
    }
    if let Some(u) = untils.iter().find(|u| u.needs_pr()).filter(|_| !target.pr) {
        return Err(Box::new(Invocation::failed(
            format!("an issue has no {}", u.word()),
            "`merged`, `checks`, `review` and `coderabbit` are a pull request's; an issue can \
             be watched for `closed` or `comment`. Nothing was declared.",
        )));
    }
    let every = g
        .get("every_s")
        .and_then(|s| s.as_u64())
        .map(Duration::from_secs)
        .unwrap_or(EVERY)
        .max(EVERY_MIN);
    Ok(Watch::Custom(CustomWatch(GithubCondition::new(
        target, untils, every,
    ))))
}

/// The TTL, bounded and refused rather than clamped when it is over: clamping would leave
/// the caller believing a number the monitor does not have. The refusal names the cap.
fn ttl_of(args: &Value) -> Result<Duration, Box<Invocation>> {
    ttl_within(args, DEFAULT_TTL, MAX_TTL)
}

/// [`ttl_of`] for a watch with caps of its own - a GitHub watch lives for days
/// (`exec::github`).
fn ttl_within(args: &Value, default: Duration, cap: Duration) -> Result<Duration, Box<Invocation>> {
    let Some(ms) = args.get("ttl_ms").and_then(|v| v.as_u64()) else {
        return Ok(default);
    };
    let d = Duration::from_millis(ms.max(1));
    if d > cap {
        return Err(Box::new(Invocation::failed(
            format!("a ttl of {:.0}s is past the cap", d.as_secs_f32()),
            format!(
                "the cap is {:.0}s and nothing was declared. A monitor is bounded so \
                 that one whose reason has passed dies without anybody remembering \
                 it, and a ttl nobody caps is not a bound. Ask for {} ms or less, and \
                 renew it with action=\"renew\" if the reason is still live.",
                cap.as_secs_f32(),
                cap.as_millis()
            ),
        )));
    }
    Ok(d)
}

/// Clause 1 for a monitor name that is not there: what IS watching, and what has
/// already settled - because a name that fired a minute ago is the most likely
/// thing somebody is asking about.
fn unknown_monitor(host: &dyn ProcessHost, asked: &str) -> Invocation {
    let Some(monitors) = host.monitors() else {
        return Invocation::failed(format!("no monitor called `{asked}`"), String::new());
    };
    let live = monitors.list();
    let mut body = if live.is_empty() {
        "nothing is watching right now.".to_string()
    } else {
        let mut s = format!("{} monitor(s) watching:\n", live.len());
        for m in &live {
            s.push_str(&format!(
                "  {} — {} — owned by {}\n",
                m.name,
                m.watch.describe(),
                m.owner
            ));
        }
        s
    };
    if let Some(done) = monitors.firings().into_iter().find(|f| f.name == asked) {
        body.push_str(&format!(
            "\n`{asked}` has already ended: {}. It is in `job_list`'s record.\n",
            done.fired.word()
        ));
    }
    Invocation::failed(format!("no monitor called `{asked}` is watching"), body)
}

/// The scopes and jobs a monitor could name, for `EXPLAIN`-style callers.
pub fn watchable(host: &dyn ProcessHost) -> (Vec<JobId>, Vec<ScopeId>) {
    (
        host.jobs().into_iter().map(|j| j.id).collect(),
        host.scopes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Monitors;

    /// If this fails, an argument has come back that brings the whole failure mode with it:
    /// a pattern a shell matches against output that includes the shell.
    #[test]
    fn no_monitor_tool_grows_a_pattern_argument() {
        let s = Monitor.schema();
        let names = s.param_names().join(",");
        for banned in [
            "pattern",
            "match",
            "cmdline",
            // `command` is now a legitimate condition - run a command and fire on
            // its exit - not a process-name pattern. The rest stay banned.
            "name_regex",
            "grep",
            "regex",
            "predicate",
            // `until` is no longer banned: R511 gave `command` watches `until: true` - a
            // BOOLEAN that re-runs the caller's own line until it exits 0, which matches
            // nothing. The ban below is on arguments that match, so what it protects is
            // checked directly: every one of them is a string the tool would have to match.
            "shell",
            // `process` is not banned: the in-process finder drops this daemon, its ancestors
            // and its protected pids, and the monitor holds (pid, start time) handles, so no
            // pattern is polled. `host` stays banned: it makes a loopback check a network reach.
            "host",
            "url",
        ] {
            assert!(
                !names.contains(banned),
                "`monitor` grew a `{banned}` argument. A condition written as a \
                 pattern matches the process evaluating it — measured seven times in \
                 one session on this box, the seventh killing a running command. A \
                 monitor keys on a handle or a cgroup, never a pattern.",
            );
        }
        // And what a match would need is still absent: every argument this tool takes is a
        // handle, a number, a path or a boolean — never a string it matches against output.
        for free in ["until", "every_s"] {
            let t = s.parameters["properties"][free]["type"]
                .as_str()
                .unwrap_or("");
            assert!(
                matches!(t, "boolean" | "integer"),
                "`{free}` is a `{t}`; a string here would be a pattern a model writes \
                 and the tool matches with, which is the whole failure mode above."
            );
        }
    }

    #[test]
    fn monitor_declares_exec_and_not_network_and_lints_clean() {
        let s = Monitor.schema();
        // Exec: it leaves something watching after the turn.
        assert_eq!(s.access, Access::Exec);
        assert!(!s.access.is_unattended(), "a monitor must reach the gate");
        // NOT network: the port watch is loopback-only and has no host argument,
        // which is what keeps a cgroup watch from being network-gated.
        assert_ne!(s.access, Access::Network);
        assert_eq!(crate::schema::lint_description(&s.description), vec![]);
    }

    /// The description names every condition the schema takes: it listed
    /// six, and said there was "deliberately no way to watch a shell command" beside a
    /// `command` property.
    #[test]
    fn the_description_names_every_condition_in_the_schema() {
        let s = Monitor.schema();
        for k in [
            "job", "scope", "path", "port", "timer_ms", "command", "pid", "process", "github",
        ] {
            assert!(s.param_names().contains(&k), "schema lacks `{k}`");
            assert!(
                s.description.contains(&format!("`{k}`")),
                "description does not name `{k}`"
            );
        }
        assert!(!s.description.contains("no way to watch a shell command"));
    }

    #[test]
    fn a_ttl_over_the_cap_is_refused_and_names_the_cap() {
        let over = serde_json::json!({"ttl_ms": MAX_TTL.as_millis() as u64 + 1});
        let e = ttl_of(&over).unwrap_err();
        assert!(e.payload.contains("cap is"), "{}", e.payload);
        assert!(e.payload.contains("nothing was declared"), "{}", e.payload);
        // And the default is what an absent argument gets, not the cap.
        assert_eq!(ttl_of(&serde_json::json!({})).unwrap(), DEFAULT_TTL);
    }

    /// A `github` watch is read from a URL or a repo and number, refuses what an issue cannot
    /// have, and lives within its own week rather than the ordinary hour.
    #[test]
    fn a_github_watch_is_read_and_bounded_by_its_own_cap() {
        use crate::exec::github::{GITHUB_DEFAULT_TTL, GITHUB_MAX_TTL};
        let w = github_watch(&serde_json::json!({
            "url": "https://github.com/stroppy-io/stroppy/pull/412", "until": "checks"
        }))
        .unwrap();
        assert_eq!(
            w.describe(),
            "pull request stroppy-io/stroppy#412 until its checks finishing"
        );
        assert_eq!(w.max_ttl(), GITHUB_MAX_TTL);
        let w = github_watch(&serde_json::json!({"repo": "o/r", "issue": 7, "until": "comment"}))
            .unwrap();
        assert_eq!(w.describe(), "issue o/r#7 until a new comment");
        let e = github_watch(&serde_json::json!({"repo": "o/r", "issue": 7, "until": "checks"}))
            .unwrap_err();
        assert!(e.payload.contains("pull request's"), "{}", e.payload);
        assert!(
            github_watch(&serde_json::json!({"url": "https://github.com/o/r/pull/1"})).is_err()
        );
        assert!(
            github_watch(&serde_json::json!({"repo": "nope", "pr": 1, "until": "closed"})).is_err()
        );
        let day = ttl_within(&serde_json::json!({}), GITHUB_DEFAULT_TTL, GITHUB_MAX_TTL).unwrap();
        assert_eq!(day, GITHUB_DEFAULT_TTL);
        let two_days = serde_json::json!({"ttl_ms": 2 * 24 * 3600 * 1000u64});
        assert!(ttl_within(&two_days, GITHUB_DEFAULT_TTL, GITHUB_MAX_TTL).is_ok());
        assert!(
            ttl_of(&two_days).is_err(),
            "the ordinary cap still holds for other watches"
        );
    }

    /// A pull request already watched gets no second watch - the refusal names the one that
    /// has it and gives the single call for both: stroppy armed nine watches for three pull
    /// requests, three conditions apiece.
    #[test]
    fn a_second_watch_on_a_watched_pull_request_is_refused_with_the_one_call() {
        use crate::exec::monitor::{DEFAULT_TTL, Monitors};
        use crate::exec::scope::{ScopeId, ScopeKind};
        let ms = std::sync::Arc::new(Monitors::new());
        let scope = ScopeId {
            kind: ScopeKind::Session,
            name: "s".into(),
            path: std::env::temp_dir(),
        };
        let first = github_watch(&serde_json::json!({
            "repo": "stroppy-io/stroppy", "pr": 226, "until": "review"
        }))
        .unwrap();
        ms.declare(
            "pr226-review",
            scope,
            first,
            None,
            "turn 1",
            DEFAULT_TTL,
            false,
        )
        .unwrap();
        let args = serde_json::json!({
            "name": "pr226-checks",
            "github": {"repo": "stroppy-io/stroppy", "pr": 226, "until": ["checks", "closed"]}
        });
        let second = github_watch(&args["github"]).unwrap();
        let inv = already_watched(&ms, &second, "pr226-checks", &args).expect("refused");
        assert!(
            inv.payload
                .contains("is already watched, by `pr226-review` (review)")
                || inv.payload.contains("pr226-review"),
            "{}",
            inv.payload
        );
        assert!(
            inv.payload
                .contains(r#""until":["review","checks","closed"]"#),
            "the one call covers all of it: {}",
            inv.payload
        );
        let other = github_watch(&serde_json::json!({
            "repo": "stroppy-io/stroppy", "pr": 227, "until": "checks"
        }))
        .unwrap();
        assert!(
            already_watched(&ms, &other, "pr227", &serde_json::json!({})).is_none(),
            "another pull request is its own watch"
        );
    }

    /// The VM-placement shape (R447): a process host WITH a monitor mechanism - the pid and
    /// `process` arms are reachable - whose backend answers `host_label` with another machine.
    /// `FirecodeBackend` is exactly this: a local `HostProcesses` and a label saying otherwise.
    struct PlacedProcesses {
        monitors: std::sync::Arc<Monitors>,
        /// The machine this host's `probe` answers from (R452). `None` is a machine that
        /// cannot be reached - what the R447 refusal tests hand it.
        machine: Option<std::sync::Arc<crate::testing::PlacedMachine>>,
        /// What the process host itself calls its workspace (R489). A whole-host session's
        /// is `/`, which is NOT where the session works - the cwd is, via `workspace_path`.
        workspace: Option<std::path::PathBuf>,
        /// The owner scope a declared watch gets (R452): a directory that exists, so the
        /// poller's owner check does not end the watch before the test reads it back.
        scope: ScopeId,
    }

    impl ProcessHost for PlacedProcesses {
        fn describe(&self) -> String {
            "a placed host's table".into()
        }
        fn probe(&self, argv: &[String]) -> Result<String, crate::exec::ExecError> {
            match &self.machine {
                Some(m) => m.probe(argv),
                None => Err(crate::exec::ExecError::Spawn(
                    "the machine cannot be reached".into(),
                )),
            }
        }
        fn spawn(
            &self,
            _req: &crate::exec::SpawnRequest,
        ) -> Result<crate::exec::JobId, crate::exec::ExecError> {
            Err(crate::exec::ExecError::Spawn(
                "a fixture starts nothing".into(),
            ))
        }
        fn arm_deadline(&self, _job: &crate::exec::JobId, _after: Duration) {}
        fn wait_job(
            &self,
            _job: &crate::exec::JobId,
            _deadline: Duration,
        ) -> Result<crate::exec::Waited, crate::exec::ExecError> {
            Err(crate::exec::ExecError::NoSuchJob(
                "a fixture waits for nothing".into(),
            ))
        }
        fn wait_scope(
            &self,
            _scope: &ScopeId,
            _deadline: Duration,
        ) -> Result<crate::exec::Waited, crate::exec::ExecError> {
            Err(crate::exec::ExecError::NoScopes(
                "a fixture waits for no scope".into(),
            ))
        }
        fn job(&self, _job: &crate::exec::JobId) -> Option<crate::exec::JobView> {
            None
        }
        fn jobs(&self) -> Vec<crate::exec::JobView> {
            Vec::new()
        }
        fn output(
            &self,
            _job: &crate::exec::JobId,
            _from: u64,
            _limit: usize,
        ) -> Result<crate::exec::OutputSlice, crate::exec::ExecError> {
            Err(crate::exec::ExecError::NoSuchJob(
                "a fixture has no output".into(),
            ))
        }
        fn kill_job_as(
            &self,
            _job: &crate::exec::JobId,
            _by: &str,
        ) -> Result<crate::exec::Reaping, crate::exec::ExecError> {
            Err(crate::exec::ExecError::NoSuchJob(
                "a fixture ends nothing".into(),
            ))
        }
        fn end_scope(
            &self,
            _scope: &ScopeId,
        ) -> Result<crate::exec::Reaping, crate::exec::ExecError> {
            Err(crate::exec::ExecError::NoScopes(
                "a fixture ends no scope".into(),
            ))
        }
        fn promote(
            &self,
            _job: &crate::exec::JobId,
            _to: ScopeKind,
            _name: Option<&str>,
            _how: letibot_transcript::Backgrounding,
        ) -> Result<crate::exec::Promotion, crate::exec::ExecError> {
            Err(crate::exec::ExecError::NoScopes(
                "a fixture promotes nothing".into(),
            ))
        }
        fn promotions(&self) -> Vec<crate::exec::Promotion> {
            Vec::new()
        }
        fn scopes(&self) -> Vec<ScopeId> {
            Vec::new()
        }
        fn reap_log(&self) -> Vec<crate::exec::Reaping> {
            Vec::new()
        }
        fn protected(&self) -> Vec<crate::exec::Protected> {
            Vec::new()
        }
        fn scope_for(
            &self,
            _kind: ScopeKind,
            _name: Option<&str>,
        ) -> Result<ScopeId, crate::exec::ExecError> {
            Ok(self.scope.clone())
        }
        fn monitors(&self) -> Option<&std::sync::Arc<Monitors>> {
            Some(&self.monitors)
        }
        fn workspace(&self) -> Option<&std::path::Path> {
            self.workspace.as_deref()
        }
    }

    struct PlacedVmBackend {
        processes: std::sync::Arc<PlacedProcesses>,
    }

    impl crate::backend::ExecBackend for PlacedVmBackend {
        fn run(
            &self,
            _cmd: &crate::backend::Command,
        ) -> Result<crate::backend::Output, crate::backend::BackendError> {
            Err(crate::backend::BackendError::Unsupported(
                "a fixture runs nothing",
            ))
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, crate::backend::BackendError> {
            Err(crate::backend::BackendError::NotFound(path.to_string()))
        }
        fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), crate::backend::BackendError> {
            Err(crate::backend::BackendError::Unsupported(
                "a fixture writes nothing",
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
            "lab1x3 in a firecode VM".into()
        }
        fn processes_arc(&self) -> Option<std::sync::Arc<dyn ProcessHost>> {
            Some(self.processes.clone())
        }
        fn processes(&self) -> Option<&dyn ProcessHost> {
            Some(self.processes.as_ref())
        }
        fn host_label(&self) -> Option<String> {
            Some("lab1x3 in a firecode VM".into())
        }
    }

    /// R447: the `pid` and `process` arms resolve against THIS daemon's process table, so a
    /// placed session's monitor must refuse by the placed host's name - not arm a watcher over
    /// a pid of the daemon's box while the session works elsewhere.
    #[test]
    fn a_placed_session_pid_and_process_watches_refuse_by_the_hosts_name() {
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(Monitor)).unwrap();
        let processes = std::sync::Arc::new(PlacedProcesses {
            monitors: std::sync::Arc::new(Monitors::new()),
            machine: None,
            workspace: None,
            scope: ScopeId {
                kind: ScopeKind::Session,
                name: "s".into(),
                path: std::env::temp_dir(),
            },
        });
        let rt = crate::runtime::ToolRuntime::new(reg, Box::new(PlacedVmBackend { processes }))
            .with_gate(Box::new(Admit));
        for (arm, args) in [
            (
                "pid",
                serde_json::json!({"name": "m1", "pid": 4_000_001u64}),
            ),
            (
                "process",
                serde_json::json!({"name": "m2", "process": "sleep 7.4471"}),
            ),
        ] {
            let r = rt.invoke(
                "t",
                &letibot_transcript::ToolCall {
                    id: "c".into(),
                    name: "monitor".into(),
                    arguments: args.to_string(),
                },
                &mut crate::NullToolSink,
            );
            assert!(
                matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
                "the `{arm}` arm was not refused: {}",
                r.payload
            );
            assert!(
                r.payload.contains("lab1x3"),
                "the `{arm}` refusal must name the placed host: {}",
                r.payload
            );
            assert!(
                r.payload.contains("Nothing was declared"),
                "the `{arm}` refusal must say nothing was declared: {}",
                r.payload
            );
        }
    }

    /// R452: on a placed session the `pid` arm resolves the pid through the machine's table
    /// and declares a watch that polls the machine: the payload names the watched pid and the
    /// host, and the watch is live in the monitors for `job_list` to show.
    #[test]
    fn a_placed_session_pid_watch_is_declared_over_the_machines_pid() {
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(Monitor)).unwrap();
        let dir = crate::backend::tempdir::TempDir::new();
        let machine = std::sync::Arc::new(crate::testing::PlacedMachine::new(
            &["dead 4001 1 S 500 0.0 1000 sleep 7.4471"],
            &[],
        ));
        let processes = std::sync::Arc::new(PlacedProcesses {
            monitors: std::sync::Arc::new(Monitors::new()),
            machine: Some(machine.clone()),
            workspace: None,
            scope: ScopeId {
                kind: ScopeKind::Session,
                name: "s".into(),
                path: dir.path().to_path_buf(),
            },
        });
        let monitors = processes.monitors.clone();
        let rt = crate::runtime::ToolRuntime::new(
            reg,
            Box::new(crate::testing::PlacedRemote {
                host: "lab1x3".into(),
                machine,
                processes: Some(processes),
            }),
        )
        .with_gate(Box::new(Admit));
        let r = rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "monitor".into(),
                arguments: serde_json::json!({"name": "m1", "pid": 4001u64}).to_string(),
            },
            &mut crate::NullToolSink,
        );
        assert!(
            !matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "the pid watch was not declared: {}",
            r.payload
        );
        assert!(
            r.payload.contains("4001") && r.payload.contains("lab1x3"),
            "the payload must name the watched pid and the placed host: {}",
            r.payload
        );
        assert!(
            monitors.get("m1").is_some(),
            "the watch must be live in the monitors, for job_list to show"
        );
    }

    /// R452: on a placed session the `process` arm matches the machine's table through its
    /// backend and declares a watch that polls the machine - and a pattern that matches a live
    /// process of THIS box matches nothing there, because the machine's table is what is read.
    #[test]
    fn a_placed_session_process_watch_is_declared_over_the_machines_processes() {
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut child = std::process::Command::new("sleep")
            .arg("7.4473")
            .spawn()
            .expect("sleep");
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(Monitor)).unwrap();
        let dir = crate::backend::tempdir::TempDir::new();
        let machine = std::sync::Arc::new(crate::testing::PlacedMachine::new(
            &[
                "dead 4001 1 S 500 0.0 1000 sleep 7.4471",
                "dead 4002 1 S 900 0.0 2000 sleep 7.4472",
            ],
            &[],
        ));
        let processes = std::sync::Arc::new(PlacedProcesses {
            monitors: std::sync::Arc::new(Monitors::new()),
            machine: Some(machine.clone()),
            workspace: None,
            scope: ScopeId {
                kind: ScopeKind::Session,
                name: "s".into(),
                path: dir.path().to_path_buf(),
            },
        });
        let monitors = processes.monitors.clone();
        let mut rt = crate::runtime::ToolRuntime::new(
            reg,
            Box::new(crate::testing::PlacedRemote {
                host: "lab1x3".into(),
                machine,
                processes: Some(processes),
            }),
        )
        .with_gate(Box::new(Admit));
        let invoke = |rt: &mut crate::runtime::ToolRuntime, args: serde_json::Value| {
            rt.invoke(
                "t",
                &letibot_transcript::ToolCall {
                    id: "c".into(),
                    name: "monitor".into(),
                    arguments: args.to_string(),
                },
                &mut crate::NullToolSink,
            )
        };
        let r = invoke(
            &mut rt,
            serde_json::json!({"name": "m2", "process": "sleep 7.4471"}),
        );
        assert!(
            !matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "the process watch was not declared: {}",
            r.payload
        );
        assert!(
            r.payload.contains("is watching") && r.payload.contains("lab1x3"),
            "the payload must say what is watched and where: {}",
            r.payload
        );
        assert!(
            r.notes
                .iter()
                .any(|n| n.contains("watching 1 process(es) found now on lab1x3")),
            "the notes must say what was found on the placed host: {:?}",
            r.notes
        );
        assert!(
            monitors.get("m2").is_some(),
            "the watch must be live in the monitors, for job_list to show"
        );
        // The local box runs `sleep 7.4473` right now; the machine does not, and the refusal
        // names the machine - the local table was not the answer.
        let r = invoke(
            &mut rt,
            serde_json::json!({"name": "m3", "process": "sleep 7.4473"}),
        );
        child.kill().ok();
        child.wait().ok();
        assert!(
            matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
            "the local process was watched instead of the machine's table: {}",
            r.payload
        );
        // What was searched and WHERE is the refusal's reason, rendered above the payload -
        // the shape the local arm's refusal has, and what the model reads.
        let said = r.render();
        assert!(
            said.contains("no process of this user on lab1x3"),
            "the refusal must say what was searched and where: {said}"
        );
    }

    /// R452: the placed condition fires when the machine loses the process - a pid answered by
    /// a much younger process is reuse and counts as gone - and when the machine cannot be
    /// reached it keeps watching, because "all gone" on a host that did not answer is a lie.
    #[test]
    fn the_placed_condition_fires_when_the_machine_loses_the_process_not_when_it_cannot_be_reached()
    {
        use crate::exec::monitor::Condition;
        let host_of = |machine: Option<std::sync::Arc<crate::testing::PlacedMachine>>| {
            std::sync::Arc::new(PlacedProcesses {
                monitors: std::sync::Arc::new(Monitors::new()),
                machine,
                workspace: None,
                scope: ScopeId {
                    kind: ScopeKind::Session,
                    name: "s".into(),
                    path: std::env::temp_dir(),
                },
            })
        };
        let machine = std::sync::Arc::new(crate::testing::PlacedMachine::new(
            &["dead 4001 1 S 500 0.0 1000 sleep 7.4471"],
            &[],
        ));
        let cond = placed::PlacedProcessCondition::over(
            host_of(Some(machine.clone())),
            vec![(4001u32, 500u64)],
            "pid 4001 on lab1x3",
        );
        // The row stands, at the age the machine counted: the process is there.
        assert!(
            cond.met().is_none(),
            "the process is on the machine's table; the watch must not fire"
        );
        // The machine loses the process: met, in the words that say so.
        machine.table.lock().expect("table").clear();
        let met = cond
            .met()
            .expect("the condition must fire when the machine loses the process");
        assert!(
            met.contains("4001") && met.contains("all 1 gone"),
            "{}",
            met
        );
        // A pid the machine answers with a much younger process: pid reuse - the watched
        // process is gone even though the pid is there.
        let young = std::sync::Arc::new(crate::testing::PlacedMachine::new(
            &["dead 4001 1 S 3 0.0 100 sleep 7.4472"],
            &[],
        ));
        let cond = placed::PlacedProcessCondition::over(
            host_of(Some(young)),
            vec![(4001u32, 500u64)],
            "pid 4001 on lab1x3",
        );
        assert!(
            cond.met().is_some(),
            "a pid answered by a much younger process is reuse; the watched process is gone"
        );
        // A machine that cannot be reached: the poll is unanswered, so it keeps watching.
        let cond = placed::PlacedProcessCondition::over(
            host_of(None),
            vec![(4001u32, 500u64)],
            "pid 4001 on lab1x3",
        );
        assert!(
            cond.met().is_none(),
            "an unreachable machine must not read as news; the TTL ends such a watch"
        );
    }

    /// R458: a fixture that DECLARES - a host whose owner resolves - for the `command`
    /// arm's end-to-end tests below. R452's `scope` field is that owner: a directory that
    /// exists, so the poller's owner check does not end the watch before the test reads it
    /// back.
    fn declaring_runtime() -> (crate::runtime::ToolRuntime, std::sync::Arc<Monitors>) {
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(Monitor)).unwrap();
        let monitors = std::sync::Arc::new(Monitors::new());
        let dir = std::env::temp_dir().join(format!("r458-declaring-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let processes = std::sync::Arc::new(PlacedProcesses {
            monitors: monitors.clone(),
            // Nothing is placed for the `command` arm: the line runs on this box's fast path.
            machine: None,
            workspace: None,
            scope: ScopeId {
                kind: ScopeKind::Session,
                name: "s".into(),
                path: dir,
            },
        });
        let rt = crate::runtime::ToolRuntime::new(reg, Box::new(PlacedVmBackend { processes }))
            .with_gate(Box::new(Admit));
        (rt, monitors)
    }

    fn declare(rt: &crate::runtime::ToolRuntime, args: Value) -> String {
        rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "monitor".into(),
                arguments: args.to_string(),
            },
            &mut crate::NullToolSink,
        )
        .payload
    }

    /// R458: a `command` monitor is a shell line, the way a `bash` call's is. `while true;
    /// do …; done` - the reported shape - runs and keeps running, instead of being split
    /// on whitespace so that `while` is a program name and dies ENOENT between turns.
    #[test]
    fn a_command_monitor_runs_through_a_shell_and_keeps_running() {
        let (rt, monitors) = declaring_runtime();
        let dir = std::env::temp_dir().join(format!("r458-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("lines");
        // A `while true` loop's shape, bounded so no orphan outlives the test.
        let cmd = format!(
            "n=0; while true; do echo x >> {}; n=$((n+1)); [ $n -ge 20 ] && break; sleep 0.1; done",
            file.display()
        );
        let r = rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "monitor".into(),
                arguments: serde_json::json!({"name": "shell-loop", "command": cmd}).to_string(),
            },
            &mut crate::NullToolSink,
        );
        assert!(
            matches!(r.outcome, letibot_transcript::ToolOutcome::Ok),
            "the loop was not declared: {}",
            r.payload
        );
        // The loop's lines land while it runs, and the watch is still watching.
        let mut lines = 0;
        for _ in 0..100 {
            lines = std::fs::read_to_string(&file)
                .map(|s| s.lines().count())
                .unwrap_or(0);
            if lines >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            lines >= 2,
            "the loop never ran through a shell - its lines are the news: {}",
            r.payload
        );
        assert!(
            monitors.get("shell-loop").is_some(),
            "the watch stopped watching its own running command"
        );
        let _ = declare(
            &rt,
            serde_json::json!({"name": "shell-loop", "action": "retire"}),
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R458: a command that is already dead fails the DECLARE - with its exit code and
    /// the tail of its stderr - instead of being accepted and dying between turns as a
    /// broken watch nobody hears from. This is also what makes a restart's notice say
    /// "NOT re-armed" for a dead monitor: the re-declare fails the same way.
    #[test]
    fn a_command_that_dies_at_once_fails_the_declare_with_its_exit_and_stderr() {
        let (rt, monitors) = declaring_runtime();
        for (name, cmd, want) in [
            ("dies3", "echo oops >&2; exit 3", "3"),
            ("notfound", "r458-no-such-program-9f3a", "127"),
        ] {
            let r = rt.invoke(
                "t",
                &letibot_transcript::ToolCall {
                    id: "c".into(),
                    name: "monitor".into(),
                    arguments: serde_json::json!({"name": name, "command": cmd}).to_string(),
                },
                &mut crate::NullToolSink,
            );
            assert!(
                matches!(r.outcome, letibot_transcript::ToolOutcome::Failed { .. }),
                "`{name}` was accepted though its command is dead: {}",
                r.payload
            );
            assert!(
                r.payload.contains(want),
                "the refusal must carry the exit code {want}: {}",
                r.payload
            );
            if name == "dies3" {
                assert!(
                    r.payload.contains("oops"),
                    "the refusal must carry the command's stderr: {}",
                    r.payload
                );
            }
            assert!(monitors.get(name).is_none(), "`{name}` was declared anyway");
        }
    }

    /// R489: the unconfined (whole-host) shape - a backend rooted at `/`, the whole host,
    /// and a cwd that is the session's workspace. The two differ, and that is the point:
    /// the root answers what a session may REACH, the cwd where it WORKS.
    struct WholeHostBackend {
        processes: std::sync::Arc<PlacedProcesses>,
        cwd: std::path::PathBuf,
    }

    impl crate::backend::ExecBackend for WholeHostBackend {
        fn run(
            &self,
            _cmd: &crate::backend::Command,
        ) -> Result<crate::backend::Output, crate::backend::BackendError> {
            Err(crate::backend::BackendError::Unsupported(
                "a fixture runs nothing",
            ))
        }
        fn read(&self, path: &str) -> Result<Vec<u8>, crate::backend::BackendError> {
            Err(crate::backend::BackendError::NotFound(path.to_string()))
        }
        fn write(&self, _path: &str, _bytes: &[u8]) -> Result<(), crate::backend::BackendError> {
            Err(crate::backend::BackendError::Unsupported(
                "a fixture writes nothing",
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
            "this box, unconfined".into()
        }
        fn root_path(&self) -> Option<String> {
            Some("/".into())
        }
        fn workspace_path(&self) -> Option<String> {
            Some(self.cwd.to_string_lossy().into_owned())
        }
        fn processes_arc(&self) -> Option<std::sync::Arc<dyn ProcessHost>> {
            Some(self.processes.clone())
        }
        fn processes(&self) -> Option<&dyn ProcessHost> {
            Some(self.processes.as_ref())
        }
    }

    /// R489 (mac1 #4421): on an unconfined session the backend is rooted at `/` and the
    /// session works in its cwd. A relative `path` watch must resolve against the cwd:
    /// joined onto the root it watches `/rel/file`, which nothing ever writes, so the
    /// watch never fires. Red without the fix: the declared watch is over the host's
    /// root and the write to the session's cwd fires nothing.
    #[test]
    fn a_relative_path_watch_resolves_against_the_cwd_not_the_hosts_root() {
        let dir = std::env::temp_dir().join(format!("r489-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cwd = dir.join("session");
        std::fs::create_dir_all(&cwd).unwrap();
        let monitors = std::sync::Arc::new(Monitors::new());
        let processes = std::sync::Arc::new(PlacedProcesses {
            monitors: monitors.clone(),
            machine: None,
            // A whole-host session's process host is rooted at `/`.
            workspace: Some(std::path::PathBuf::from("/")),
            scope: ScopeId {
                kind: ScopeKind::Session,
                name: "s".into(),
                path: dir.clone(),
            },
        });
        struct Admit;
        impl crate::runtime::Gate for Admit {
            fn admit(&mut self, _: &crate::runtime::GateCall<'_>) -> crate::runtime::GateDecision {
                crate::runtime::GateDecision::Admit
            }
        }
        let mut reg = crate::runtime::Registry::new();
        reg.register(Box::new(Monitor)).unwrap();
        let rt = crate::runtime::ToolRuntime::new(
            reg,
            Box::new(WholeHostBackend {
                processes,
                cwd: cwd.clone(),
            }),
        )
        .with_gate(Box::new(Admit));
        let r = rt.invoke(
            "t",
            &letibot_transcript::ToolCall {
                id: "c".into(),
                name: "monitor".into(),
                arguments: serde_json::json!({"name": "iteration13-written", "path": "rel/file"})
                    .to_string(),
            },
            &mut crate::NullToolSink,
        );
        assert!(
            matches!(r.outcome, letibot_transcript::ToolOutcome::Ok),
            "the watch was not declared: {}",
            r.payload
        );
        let watched = monitors
            .get("iteration13-written")
            .expect("the watch is live")
            .watch
            .clone();
        match watched {
            Watch::Path(p) => assert_eq!(
                p,
                cwd.join("rel/file"),
                "the watch must be over the session's cwd, not the host's root"
            ),
            other => panic!("{other:?} is not a path watch"),
        }
        // And it fires when the file is written THERE.
        std::fs::create_dir_all(cwd.join("rel")).unwrap();
        std::fs::write(cwd.join("rel/file"), b"iteration 13").unwrap();
        let fired = monitors.tick();
        assert_eq!(
            fired.len(),
            1,
            "the write to the session's cwd must fire the watch"
        );
        match &fired[0].fired {
            Fired::Fired { why, .. } => {
                assert!(
                    why.contains("rel/file"),
                    "the firing must name the file: {why}"
                )
            }
            other => panic!("{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
