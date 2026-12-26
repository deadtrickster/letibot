//! `letibot schedule` - the fleet scheduler's verbs (docs/scheduler.md). `ls` reads the registry and
//! the state; `run`, `pause` and `resume` drop requests the hub's coordinator takes on its next tick.
//! `exec` is the run itself, spawned by the coordinator, because only this binary links the bridge.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use letibot_harnessd::scheduler::config::{self, Action};
use letibot_harnessd::scheduler::cron::{Zone, stamp};
use letibot_harnessd::scheduler::state::{self, Request, State, Verb};
use letibot_harnessd::scheduler::{self as sched, RunResult, RunSpec};

const USAGE: &str = "\
letibot schedule ls [--json]          every schedule: trigger, next fire, last result, paused
letibot schedule run PROJECT/NAME     fire one now (still skipped while its last run is going)
letibot schedule pause NAME | --all   stop firing one, or every one
letibot schedule resume NAME | --all  undo a pause
  Schedules are `[project.P.schedule.NAME]` rows in ~/.config/letibot/projects.toml. Touching
  ~/.config/letibot/scheduler.off stops every fire from any shell; removing it resumes.";

/// How long before the engine's own kill a run stops its own work, so it can say why.
const MARGIN: Duration = Duration::from_secs(20);

pub fn run(args: &[String]) -> ExitCode {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let r = match words.as_slice() {
        [] | ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["ls"] => ls(false),
        ["ls", "--json"] => ls(true),
        ["run", id] => ask(Verb::Run, id),
        ["pause", "--all"] => ask(Verb::Pause, "all"),
        ["resume", "--all"] => ask(Verb::Resume, "all"),
        ["pause", id] => ask(Verb::Pause, id),
        ["resume", id] => ask(Verb::Resume, id),
        ["exec", dir] => return exec(Path::new(dir)),
        _ => Err(format!("letibot schedule: not understood\n{USAGE}")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::from(2)
        }
    }
}

fn paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    match (
        sched::state_dir(),
        sched::registry_path(),
        sched::off_path(),
    ) {
        (Some(d), Some(r), Some(o)) => Ok((d, r, o)),
        _ => Err("no data or config directory: set HOME".into()),
    }
}

fn ask(verb: Verb, target: &str) -> Result<(), String> {
    let (dir, registry, off) = paths()?;
    if target != "all" {
        let loaded = config::load(&registry);
        if !loaded.schedules.iter().any(|s| s.id == target) {
            let known: Vec<&str> = loaded.schedules.iter().map(|s| s.id.as_str()).collect();
            return Err(format!(
                "no schedule `{target}` in {}; it has: {}",
                registry.display(),
                if known.is_empty() {
                    "none".into()
                } else {
                    known.join(", ")
                }
            ));
        }
    }
    state::put_request(
        &dir,
        &Request {
            verb: verb.clone(),
            target: target.to_string(),
            at_ms: sched::now_ms(),
        },
    )?;
    let (st, _) = State::load(&dir.join("state.json"));
    let live = sched::now_ms().saturating_sub(st.beat_ms) < 3 * sched::TICK.as_millis() as u64;
    println!(
        "{} {target}: asked; {}",
        match verb {
            Verb::Run => "run",
            Verb::Pause => "pause",
            Verb::Resume => "resume",
        },
        if live {
            "the coordinator takes it within seconds"
        } else {
            "no scheduler has beaten recently; the next coordinator start takes it"
        }
    );
    if verb == Verb::Run && (off.exists() || st.paused_all) {
        println!("note: the scheduler is off, so this run will be refused");
    }
    Ok(())
}

fn ls(json: bool) -> Result<(), String> {
    let (dir, registry, off) = paths()?;
    let loaded = config::load(&registry);
    let (st, bad) = State::load(&dir.join("state.json"));
    let pending = state::peek_requests(&dir);
    let now = sched::now_ms();
    let rows: Vec<serde_json::Value> = loaded
        .schedules
        .iter()
        .map(|s| {
            let e = st.schedules.get(&s.id).cloned().unwrap_or_default();
            let next = e
                .last_slot_ms
                .and_then(|l| s.trigger.next_after(l, Zone::Local));
            serde_json::json!({
                "id": s.id,
                "when": s.when,
                "owner": s.owner,
                "paused": e.paused,
                "next_ms": next,
                "running": e.running.as_ref().map(|r| &r.run),
                "last": e.recent.first(),
            })
        })
        .collect();
    if json {
        let v = serde_json::json!({
            "off_file": off.exists(),
            "paused_all": st.paused_all,
            "beat_ms": st.beat_ms,
            "hub": loaded.hub,
            "schedules": rows,
            "errors": loaded.errors,
            "pending": pending,
        });
        println!("{v}");
        return Ok(());
    }
    let beat = if st.beat_ms == 0 {
        "never ran".to_string()
    } else {
        format!("last beat {} s ago", now.saturating_sub(st.beat_ms) / 1000)
    };
    let mut head = format!("scheduler: {beat}");
    if let Some(h) = &loaded.hub {
        head.push_str(&format!(", hub {h}"));
    }
    if off.exists() {
        head.push_str(&format!(", OFF ({} exists)", off.display()));
    }
    if st.paused_all {
        head.push_str(", PAUSED (--all)");
    }
    println!("{head}");
    for s in &loaded.schedules {
        let e = st.schedules.get(&s.id).cloned().unwrap_or_default();
        let next = match e
            .last_slot_ms
            .and_then(|l| s.trigger.next_after(l, Zone::Local))
        {
            Some(n) if n <= now => "due now".to_string(),
            Some(n) => stamp(n),
            None => "on the first tick".into(),
        };
        let last = match (&e.running, e.recent.first()) {
            (Some(r), _) => format!("running {}", r.run),
            (None, Some(o)) => format!("{} {}: {}", stamp(o.ended_ms), o.result, o.said),
            (None, None) => "no run yet".into(),
        };
        println!(
            "  {:<28} {:<20} next {}{}  {}",
            s.id,
            s.when,
            next,
            if e.paused { " (paused)" } else { "" },
            last
        );
    }
    for e in loaded.errors.iter().chain(bad.iter()) {
        println!("  refused: {e}");
    }
    for p in pending {
        println!("  pending: {:?} {}", p.verb, p.target);
    }
    Ok(())
}

/// The run: the action, then `verify`, then `result.json`. Exit 0 only when both passed.
fn exec(dir: &Path) -> ExitCode {
    let res = match std::fs::read(dir.join("spec.json"))
        .map_err(|e| format!("{}: {e}", dir.join("spec.json").display()))
        .and_then(|b| serde_json::from_slice::<RunSpec>(&b).map_err(|e| e.to_string()))
    {
        Ok(spec) => run_spec(&spec),
        Err(why) => RunResult {
            ok: false,
            stage: "setup".into(),
            said: why,
            ..RunResult::default()
        },
    };
    println!(
        "result: {} {} - {}",
        if res.ok { "ok" } else { "FAILED" },
        res.stage,
        res.said
    );
    let _ = state::write_atomic(
        &dir.join("result.json"),
        &serde_json::to_vec_pretty(&res).unwrap_or_default(),
    );
    if res.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn fail(stage: &str, said: impl Into<String>) -> RunResult {
    RunResult {
        ok: false,
        stage: stage.into(),
        said: said.into(),
        ..RunResult::default()
    }
}

/// The instant this run must stop its own work by.
fn deadline_of(spec: &RunSpec) -> Instant {
    let left = spec.deadline_ms.saturating_sub(sched::now_ms());
    Instant::now() + Duration::from_millis(left).saturating_sub(MARGIN)
}

fn home() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".into())
}

fn expand(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", home().trim_end_matches('/')),
        None if path == "~" => home(),
        None => path.to_string(),
    }
}

fn git_head(folder: &str) -> Option<String> {
    let out = Command::new("git")
        .args(["-C", folder, "rev-parse", "HEAD"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `{worktree}`, `{base}`, `{run}`, `{date}` in an argv or a prompt.
fn fill(text: &str, spec: &RunSpec, worktree: &str, base: &str) -> String {
    let date = stamp(spec.started_ms);
    text.replace("{worktree}", worktree)
        .replace("{base}", base)
        .replace("{run}", &spec.run)
        .replace("{date}", date.split(' ').next().unwrap_or(""))
}

pub fn run_spec(spec: &RunSpec) -> RunResult {
    let until = deadline_of(spec);
    match &spec.action {
        Action::Command { argv, boxes } => {
            let boxes = if boxes.is_empty() {
                vec![spec.here.clone()]
            } else {
                boxes.clone()
            };
            let mut said = Vec::new();
            for b in &boxes {
                let folder = spec.folders.get(b).cloned().unwrap_or_else(|| "~".into());
                let local = *b == spec.here;
                let wt = if local {
                    expand(&folder)
                } else {
                    folder.clone()
                };
                let base = if local {
                    git_head(&wt).unwrap_or_default()
                } else {
                    String::new()
                };
                let argv: Vec<String> = argv.iter().map(|a| fill(a, spec, &wt, &base)).collect();
                if let Err(why) = command_on(b, local, &folder, &argv, spec, until) {
                    return fail(&why.0, format!("on {b}: {}", why.1));
                }
                if let Some(v) = &spec.verify {
                    let v: Vec<String> = v.iter().map(|a| fill(a, spec, &wt, &base)).collect();
                    if let Err(why) = command_on(b, local, &folder, &v, spec, until) {
                        let stage = if why.0 == "deadline" {
                            "deadline"
                        } else {
                            "verify"
                        };
                        return fail(stage, format!("on {b}: {}", why.1));
                    }
                }
                said.push(b.clone());
            }
            RunResult {
                ok: true,
                stage: "done".into(),
                said: format!("ran on {}", said.join(", ")),
                ..RunResult::default()
            }
        }
        Action::Prompt { .. } => prompt(spec, until),
    }
}

/// One argv on one box, in `folder`, bounded by `until`. The error is `(stage, words)`.
fn command_on(
    box_: &str,
    local: bool,
    folder: &str,
    argv: &[String],
    spec: &RunSpec,
    until: Instant,
) -> Result<(), (String, String)> {
    println!("$ [{box_}] {}", argv.join(" "));
    let mut ssh = None;
    let mut cmd = if local {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]).current_dir(expand(folder));
        // The host's `path` in front, as a remote run gets it: the daemon's own PATH (a systemd
        // unit's) does not have the operator's `~/.local/bin`. A PATH set here is what spawn searches.
        let dirs = letibot_tools::remote::Hosts::load()
            .get(box_)
            .map(|h| h.path.clone())
            .unwrap_or_default();
        if let Some(p) = local_path(&dirs, std::env::var_os("PATH")) {
            c.env("PATH", p);
        }
        c
    } else {
        let hosts = letibot_tools::remote::Hosts::load();
        let host = hosts
            .get(box_)
            .cloned()
            .ok_or_else(|| ("setup".to_string(), hosts.refusal(box_)))?;
        let s = letibot_tools::remote::Ssh::connect(
            host,
            None,
            letibot_tools::remote::Paths::from_env(),
        )
        .map_err(|e| ("setup".to_string(), e))?
        .with_mark(&spec.run);
        let script = format!(
            "cd {} && exec {}",
            remote_dir(folder),
            argv.iter()
                .map(|a| sh_quote(a))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let mut c = Command::new(s.program());
        c.args(s.argv(&s.remote_command(&script)));
        ssh = Some(s);
        c
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| ("action".to_string(), format!("`{}`: {e}", argv[0])))?;
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => {
                return Err((
                    "action".into(),
                    format!(
                        "`{}` exited {}",
                        argv.join(" "),
                        st.code().map_or("by a signal".into(), |c| c.to_string())
                    ),
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(("action".into(), e.to_string())),
        }
        if Instant::now() >= until {
            // SAFETY: the group this function started; a gone group answers ESRCH.
            unsafe {
                libc::killpg(child.id() as libc::pid_t, libc::SIGTERM);
            }
            std::thread::sleep(Duration::from_secs(3));
            unsafe {
                libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
            }
            let _ = child.wait();
            let left = ssh.as_ref().and_then(|s| s.end_session_processes(""));
            return Err((
                "deadline".into(),
                format!(
                    "`{}` was stopped at the run's deadline{}",
                    argv.join(" "),
                    left.map(|l| format!(" ({l})")).unwrap_or_default()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The host's `path` list, `~` expanded, in front of `inherited`; `None` when the list is empty.
fn local_path(
    dirs: &[String],
    inherited: Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    if dirs.is_empty() {
        return None;
    }
    let mut parts: Vec<PathBuf> = dirs.iter().map(|d| PathBuf::from(expand(d))).collect();
    if let Some(rest) = inherited {
        parts.extend(std::env::split_paths(&rest));
    }
    std::env::join_paths(parts).ok()
}

/// A folder as the far shell must spell it: `~` is that box's home, so it stays outside quotes.
fn remote_dir(folder: &str) -> String {
    match folder.strip_prefix("~/") {
        Some(rest) => format!("\"$HOME\"/{}", sh_quote(rest)),
        None if folder == "~" => "\"$HOME\"".into(),
        None => sh_quote(folder),
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A prompt into a new session in the project's hub folder (its tools on `host` when named), or
/// into a named session; then a wait until it needs attention, then `verify` in its worktree.
fn prompt(spec: &RunSpec, until: Instant) -> RunResult {
    let Action::Prompt {
        text,
        host,
        session,
        model,
        mode,
        package,
    } = &spec.action
    else {
        return fail("setup", "not a prompt");
    };
    let Some(folder) = spec.folders.get(&spec.here).map(|f| expand(f)) else {
        return fail(
            "setup",
            format!(
                "project `{}` has no folder on the hub `{}`, where a prompt's daemon runs",
                spec.project, spec.here
            ),
        );
    };
    if let Err(e) = std::env::set_current_dir(&folder) {
        return fail("setup", format!("{folder}: {e}"));
    }
    let base_before = git_head(&folder).unwrap_or_default();
    let brief = fill(text, spec, &folder, &base_before);
    let bridge = letibot_bridge::tools::Bridge::new();
    let (id, worktree, base, held) = match session {
        Some(name) => {
            let id = match bridge.resolve_session(name, Some(&folder)) {
                Ok(id) => id,
                Err(e) => return fail("action", e),
            };
            // The row is the operator's word, so it is also what the session is told sent it, and
            // what the room decides the prompt on - not a message seq the run cannot cite.
            let v = match bridge.send_from_schedule(
                &id,
                &brief,
                &spec.schedule,
                letibot_sessionlog::PromptDelivery::Queue,
            ) {
                Ok(v) => v,
                Err(e) => return fail("action", e),
            };
            // A session of another project lives where its own daemon answers, so the wait and the
            // verify go to that folder and not to the one this schedule belongs to.
            let wt = v
                .get("worktree")
                .and_then(|v| v.as_str())
                .unwrap_or(&folder)
                .to_string();
            let base = if wt == folder {
                base_before
            } else {
                git_head(&wt).unwrap_or_default()
            };
            // Only a session this run started is its to stop at the deadline.
            (id, wt, base, v["held"].as_bool().unwrap_or(true))
        }
        None => {
            let host = host.as_deref().filter(|h| *h != spec.here);
            let mode = mode
                .as_deref()
                .unwrap_or(letibot_bridge::tools::DEFAULT_MODE);
            let package = package
                .as_ref()
                .map(|p| fill(p, spec, &folder, &base_before));
            let v = match bridge.start(
                &folder,
                &brief,
                model.as_deref(),
                mode,
                host,
                None,
                package.as_deref(),
            ) {
                Ok(v) => v,
                Err(e) => return fail("action", e),
            };
            let id = v["session"].as_str().unwrap_or_default().to_string();
            let wt = v["worktree"].as_str().unwrap_or(&folder).to_string();
            let base = v["base_sha"]
                .as_str()
                .map(str::to_string)
                .unwrap_or(base_before);
            (id, wt, base, true)
        }
    };
    println!("session {id} in {worktree}");
    let (code, said) = letibot_bridge::tools::wait(&worktree, &id, until);
    let with = |mut r: RunResult| {
        r.session = Some(id.clone());
        r.worktree = Some(worktree.clone());
        r
    };
    match code {
        0 => {}
        10 => {
            return with(fail(
                "action",
                format!("the session waits on an ask: {said}"),
            ));
        }
        30 => {
            // A prompt does not own the session it prompted. A session this run only asked a turn
            // of keeps working after this run's deadline, and closing it is not the schedule's call.
            let said = if held {
                let stopped = bridge.stop(&id).err().map(|e| format!(" (stop: {e})"));
                format!(
                    "the session was still working at the deadline and was stopped{}",
                    stopped.unwrap_or_default()
                )
            } else {
                "the session was still working at the run's deadline and was left running: a \
                 schedule prompts a session it does not own"
                    .to_string()
            };
            return with(fail("deadline", said));
        }
        _ => {
            return with(fail(
                "action",
                format!("the session ended badly ({code}): {said}"),
            ));
        }
    }
    if let Some(v) = &spec.verify {
        let v: Vec<String> = v.iter().map(|a| fill(a, spec, &worktree, &base)).collect();
        if let Err(why) = command_on(&spec.here, true, &worktree, &v, spec, until) {
            let stage = if why.0 == "deadline" {
                "deadline"
            } else {
                "verify"
            };
            return with(fail(stage, why.1));
        }
    }
    with(RunResult {
        ok: true,
        stage: "done".into(),
        said: format!(
            "session {id} ended its turn{}",
            if spec.verify.is_some() {
                ", verify passed"
            } else {
                ""
            }
        ),
        ..RunResult::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn spec(argv: &[&str], verify: Option<&[&str]>, dir: &Path, secs: u64) -> RunSpec {
        let now = sched::now_ms();
        RunSpec {
            run: "p.s-1".into(),
            schedule: "p/s".into(),
            project: "p".into(),
            action: Action::Command {
                argv: argv.iter().map(|s| s.to_string()).collect(),
                boxes: Vec::new(),
            },
            verify: verify.map(|v| v.iter().map(|s| s.to_string()).collect()),
            folders: BTreeMap::from([("hub".to_string(), dir.display().to_string())]),
            here: "hub".into(),
            started_ms: now,
            deadline_ms: now + secs * 1000,
            owner: "cc@letibot".into(),
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("letibot-schedule-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_command_runs_in_the_project_folder_and_its_verify_passes() {
        let d = scratch("ok");
        let r = run_spec(&spec(
            &["touch", "ran-{run}"],
            Some(&["test", "-f", "{worktree}/ran-{run}"]),
            &d,
            120,
        ));
        assert!(r.ok, "{r:?}");
        assert!(d.join("ran-p.s-1").is_file());
    }

    #[test]
    fn a_verify_that_fails_fails_the_run_at_verify() {
        let d = scratch("verify");
        let r = run_spec(&spec(&["true"], Some(&["false"]), &d, 120));
        assert!(!r.ok);
        assert_eq!(r.stage, "verify");
        let r = run_spec(&spec(&["false"], Some(&["true"]), &d, 120));
        assert_eq!(r.stage, "action");
    }

    #[test]
    fn a_command_past_the_deadline_is_stopped() {
        let d = scratch("deadline");
        // The run's own deadline is MARGIN before the engine's, so 21 s leaves it one.
        let t = Instant::now();
        let r = run_spec(&spec(&["sleep", "600"], None, &d, 21));
        assert_eq!(r.stage, "deadline", "{r:?}");
        assert!(t.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_remote_folder_keeps_its_tilde_outside_the_quotes() {
        assert_eq!(remote_dir("~/Projects/x y"), "\"$HOME\"/'Projects/x y'");
        assert_eq!(remote_dir("/abs"), "'/abs'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
    }
}
