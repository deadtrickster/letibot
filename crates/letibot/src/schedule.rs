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
use letibot_harnessd::scheduler::{self as sched, RunResult, RunSession, RunSpec};

const USAGE: &str = "\
letibot schedule ls [--json]          every schedule: trigger, next fire, last result, paused
letibot schedule run PROJECT/NAME     fire one now (still skipped while its last run is going)
letibot schedule pause NAME | --all   stop firing one, or every one
letibot schedule resume NAME | --all  undo a pause
  Schedules are `[project.P.schedule.NAME]` rows in ~/.config/letibot/projects.toml. Touching
  ~/.config/letibot/scheduler.off stops every fire from any shell; removing it resumes.";

/// How long before the engine's own kill a run stops its own work, so it can say why.
const MARGIN: Duration = Duration::from_secs(20);

/// The directory this process was started as a run in, set once by `exec`. The run's own cwd moves
/// to the project folder as soon as the action starts, so the place the clock reads
/// (`<run dir>/session.json`) cannot be found by asking the cwd.
static RUN_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Say which session this run started, as soon as it has one: if this process dies, the clock has
/// no `result.json` and no watcher left, and the session's daemon is the only witness to what
/// became of the work. Written once, early, and never rewritten.
fn record_session(session: &str, socket: &str) {
    let Some(dir) = RUN_DIR.get() else { return };
    if session.is_empty() {
        return;
    }
    let _ = state::write_atomic(
        &dir.join("session.json"),
        &serde_json::to_vec_pretty(&RunSession {
            session: session.to_string(),
            socket: socket.to_string(),
            sent_ms: sched::now_ms(),
        })
        .unwrap_or_default(),
    );
}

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
    let _ = RUN_DIR.set(dir.to_path_buf());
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

/// The commit `{base}` names: where a package's branch is cut from - the repository's queue
/// target, asked of the resolver a package start asks, so the brief and the worktree it briefs
/// cannot come from different commits. A folder that is no repository keeps its own HEAD.
fn cut_base(folder: &str) -> String {
    let path = std::path::Path::new(folder);
    letibot_tools::git::repo_of_worktree(path)
        .and_then(|repo| {
            letibot_harnessd::mergequeue::base::resolve(&repo, path, None)
                .ok()
                .map(|b| b.sha)
        })
        .unwrap_or_else(|| git_head(folder).unwrap_or_default())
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
        if let Some(p) = letibot_tools::remote::Hosts::load().local_path(box_) {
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

/// One card the session stopped on, read off the words `wait` answers with (`Ask::to_json`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Card {
    req_id: String,
    kind: String,
    tool: String,
    target: String,
    summary: String,
    options: Vec<String>,
}

impl Card {
    /// The card from `wait`'s words. A card that names no id is nobody's to answer, so it is an
    /// error rather than an ask the owner cannot act on.
    fn of(said: &str) -> Result<Card, String> {
        let v: serde_json::Value = serde_json::from_str(said).map_err(|e| {
            format!("the session waits on an ask said as nothing readable ({e}): {said}")
        })?;
        let word = |k: &str| {
            v.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        };
        let card = Card {
            req_id: word("ask"),
            kind: word("kind"),
            tool: word("tool"),
            target: word("target"),
            summary: word("summary"),
            options: v
                .get("options")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|o| o.get("option").and_then(|v| v.as_str()))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
        };
        if card.req_id.is_empty() {
            return Err(format!(
                "the session waits on an ask that names no id, so nobody can answer it: {said}"
            ));
        }
        Ok(card)
    }

    /// The card in the few hundred characters a room line and a state row can carry.
    fn one_line(&self) -> String {
        let text = if self.summary.is_empty() {
            self.target.clone()
        } else {
            self.summary.clone()
        };
        format!(
            "{} `{}` ask {}",
            if self.kind.is_empty() {
                "card"
            } else {
                self.kind.as_str()
            },
            clip(&text, 400),
            self.req_id
        )
    }
}

/// `text` on one line, cut to `max` characters with an ellipsis.
fn clip(text: &str, max: usize) -> String {
    let one = text.replace('\n', " ");
    match one.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &one[..i]),
        None => one,
    }
}

/// Where a run's wait on its session ended.
#[derive(Debug)]
enum Ride {
    /// The session's own ending, in `wait`'s codes and never `10`: a card is ridden out here,
    /// not handed on as a failure.
    Waited(i32, String),
    /// The run's deadline passed with a card still open. The words name the ask and who was asked.
    Unanswered(String),
}

/// What a run does when its session stops on a card: ask the schedule's owner about it, once, and
/// keep waiting. A card that settles sends the run back to waiting on the session, and a session
/// that stops on a second card gets a second ask. Only the run's own deadline ends it over an open
/// card, and then the words name which ask went unanswered — a card is the owner's to answer, and
/// an unanswered one is a decision, not a bug in the run.
///
/// The three doors are the caller's, so the rule is read and tested without a daemon: `tell` asks
/// the owner, `settled` waits for one card to leave the session, `then` waits on the session again.
fn ride_asks(
    spec: &RunSpec,
    session: &str,
    first: (i32, String),
    until: Instant,
    tell: &mut dyn FnMut(&RunSpec, &str, &Card) -> Result<(), String>,
    settled: &dyn Fn(&str, &str, Instant) -> (i32, String),
    then: &mut dyn FnMut(Instant) -> (i32, String),
) -> Ride {
    let mut code = first.0;
    let mut said = first.1;
    let mut asked: Vec<String> = Vec::new();
    let mut told = String::new();
    loop {
        if code != 10 {
            return Ride::Waited(code, said);
        }
        let card = match Card::of(&said) {
            Ok(c) => c,
            Err(why) => return Ride::Waited(20, why),
        };
        if !asked.contains(&card.req_id) {
            told = match tell(spec, session, &card) {
                Ok(()) => format!("asked of {}", spec.owner),
                Err(why) => format!("the ask did not reach {}: {why}", spec.owner),
            };
            println!("{}: {told}", card.one_line());
            asked.push(card.req_id.clone());
        }
        match settled(session, &card.req_id, until) {
            // The card is gone — answered, expired or withdrawn. The session has the floor again.
            (0, _) => {
                let w = then(until);
                code = w.0;
                said = w.1;
            }
            (30, _) => {
                return Ride::Unanswered(format!(
                    "{} — {told}, and it went unanswered at the run's deadline {}",
                    card.one_line(),
                    stamp(spec.deadline_ms)
                ));
            }
            (_, why) => {
                return Ride::Waited(
                    20,
                    format!("the session went away with {} open: {why}", card.req_id),
                );
            }
        }
    }
}

/// The words the owner reads: which row and which run, which session is stopped, what the card
/// asks, the ladder it offers, how to answer it, and when the run gives up.
fn ask_words(spec: &RunSpec, session: &str, card: &Card) -> String {
    let ladder = if card.options.is_empty() {
        "no options were said".to_string()
    } else {
        card.options.join(", ")
    };
    format!(
        "{} run {}: session {} is stopped on a {}. {} (ask {}, options: {}). Answer it there with \
         `leticode_answer` (session {}, ask {}, one of those options) — asked of {}; the run \
         fails at its deadline {} if nobody does.",
        spec.schedule,
        spec.run,
        session,
        if card.kind.is_empty() {
            "card"
        } else {
            card.kind.as_str()
        },
        clip(
            &if card.summary.is_empty() {
                card.target.clone()
            } else {
                card.summary.clone()
            },
            400
        ),
        card.req_id,
        ladder,
        session,
        card.req_id,
        spec.owner,
        stamp(spec.deadline_ms),
    )
}

/// Route one card to the schedule's owner. The run's process is not the coordinator, so it dials
/// this box's room socket itself as one more connection of the scheduler seat — the same seat its
/// failure lines come from. `kind: ask` is held by the room, so it sits on the owner's board until
/// they answer it. A target the room cannot resolve to a seat holds nothing, so the same words go
/// to the host room as a `blocker`: somebody is stopped, and that is the box's own alarm.
fn ask_owner(socket: &Path, spec: &RunSpec, session: &str, card: &Card) -> Result<(), String> {
    use letibot_room::{Event, Request, Response, Seat, Speaker};
    let wake: letibot_room::client::Wake = std::sync::Arc::new(|_: &Event| {});
    let client = letibot_room::client::Client::connect_shared(
        socket,
        Speaker::top_level(sched::SEAT),
        String::new(),
        Seat::External,
        String::new(),
        wake,
    )
    .map_err(|e| format!("{}: {}", socket.display(), e.0))?;
    let words = ask_words(spec, session, card);
    let say = |kind: letibot_room::SayKind, to: Option<String>, id: String| Request::Say {
        id,
        room: String::new(),
        text: words.clone(),
        to,
        thread: None,
        refs: Vec::new(),
        attachments: Vec::new(),
        kind,
    };
    match client.request(&say(
        letibot_room::SayKind::Ask,
        Some(spec.owner.clone()),
        format!("sched-ask-{}", card.req_id),
    )) {
        // `Asked` is the room holding it: anything else and the owner was told nothing.
        Ok(Response::Asked { .. }) => Ok(()),
        Ok(Response::Refused { why, .. }) => {
            let first = format!("the room refused the ask: {why:?}");
            match client.request(&say(
                letibot_room::SayKind::Blocker,
                None,
                format!("sched-block-{}", card.req_id),
            )) {
                Ok(Response::Refused { why, .. }) => {
                    Err(format!("{first}, and the blocker: {why:?}"))
                }
                Ok(_) => Ok(()),
                Err(e) => Err(format!("{first}; the blocker did not go: {}", e.0)),
            }
        }
        Ok(other) => Err(format!("the room answered the ask with {other:?}")),
        Err(e) => Err(e.0),
    }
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
    // `{base}` is where a package of this run's branch is cut from, never the HEAD of the
    // checkout the schedule stands in: a verify reading the worktree against `{base}` has to see
    // the same cut the worktree was made from.
    let cut = cut_base(&folder);
    let brief = fill(text, spec, &folder, &cut);
    let bridge = letibot_bridge::tools::Bridge::new();
    let mut socket = String::new();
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
            // The same answer for the folder the session lives in, which may be another
            // project's: the cut of that repository, or its HEAD when it has no queue target.
            let base = cut_base(&wt);
            // Only a session this run started is its to stop at the deadline.
            (id, wt, base, v["held"].as_bool().unwrap_or(true))
        }
        None => {
            let host = host.as_deref().filter(|h| *h != spec.here);
            let mode = mode
                .as_deref()
                .unwrap_or(letibot_bridge::tools::DEFAULT_MODE);
            let package = package.as_ref().map(|p| fill(p, spec, &folder, &cut));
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
            // Which daemon this session's prompt went to. For a session named by the row the answer
            // is not here, and the witness reads the box's own records instead: the writer row's
            // pid, and that pid's launcher record.
            socket = v["socket"].as_str().unwrap_or_default().to_string();
            let base = v["base_sha"].as_str().map(str::to_string).unwrap_or(cut);
            (id, wt, base, true)
        }
    };
    println!("session {id} in {worktree}");
    record_session(&id, &socket);
    let socket = letibot_harnessd::room::socket_path();
    let first = letibot_bridge::tools::wait(&worktree, &id, until);
    let ride = ride_asks(
        spec,
        &id,
        first,
        until,
        &mut |spec, session, card| match &socket {
            Some(p) => ask_owner(p, spec, session, card),
            None => Err("this box has no room socket: set $LETIBOT_ROOM_SOCKET".to_string()),
        },
        &|session, req, until| letibot_bridge::tools::wait_card(&worktree, session, req, until),
        &mut |until| letibot_bridge::tools::wait(&worktree, &id, until),
    );
    let with = |mut r: RunResult| {
        r.session = Some(id.clone());
        r.worktree = Some(worktree.clone());
        r
    };
    let (code, said) = match ride {
        Ride::Unanswered(why) => return with(fail("deadline", why)),
        Ride::Waited(code, said) => (code, said),
    };
    match code {
        0 => {}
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

    /// `{base}` is the commit a package's branch is cut from - the repository's queue target -
    /// and not the HEAD of the checkout the schedule stands in. A verify that compares the
    /// worktree against `{base}` can only pass against the cut it was made from.
    #[test]
    fn the_base_a_brief_gets_is_the_cut_and_not_the_folder_head() {
        let d = scratch("base-cut");
        let git = |args: &[&str]| {
            let out = letibot_testenv::git_in(&d)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "`git {}`: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q", "-b", "main"]);
        letibot_testenv::repo_config(&d);
        std::fs::write(d.join("f.txt"), "one\n").unwrap();
        git(&["add", "f.txt"]);
        git(&["commit", "-q", "-m", "the target's own tip"]);
        let target = git(&["rev-parse", "main"]);
        // The folder moves off its target and stays there.
        git(&["checkout", "-q", "-b", "agent/stale"]);
        std::fs::write(d.join("f.txt"), "two\n").unwrap();
        git(&["commit", "-q", "-am", "a branch nobody lands"]);
        let head = git(&["rev-parse", "HEAD"]);
        assert_ne!(target, head, "the fixture must be the state the bug needed");

        let folder = d.display().to_string();
        assert_eq!(
            cut_base(&folder),
            target,
            "the brief was filled with the folder's HEAD again"
        );
        // The answer this replaced, asserted so the two cannot be confused for each other.
        assert_eq!(git_head(&folder).as_deref(), Some(head.as_str()));

        // A folder that is no repository keeps the answer it always gave: no commit at all.
        let plain = scratch("base-plain");
        assert_eq!(cut_base(&plain.display().to_string()), "");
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

    /// One open card as `wait` says it: `Ask::to_json`, the words the run reads.
    fn card(req: &str, tool: &str, target: &str) -> String {
        serde_json::json!({
            "ask": req,
            "kind": "permission",
            "tool": tool,
            "target": target,
            "summary": format!("`{tool}` wants exec access to `{target}`"),
            "access": "exec",
            "call_id": "call-1",
            "options": [
                {"option": "allow_once", "label": "Allow this one", "kind": "allow_once"},
                {"option": "deny", "label": "Deny", "kind": "reject_once"},
            ],
            "options_note": "",
            "choices": [],
            "deadline": null,
            "from": null,
        })
        .to_string()
    }

    /// A prompt row's spec: the schedule and its owner are what an ask is routed by.
    fn prompt_spec(tag: &str) -> RunSpec {
        let mut s = spec(&["true"], None, &scratch(tag), 120);
        s.schedule = "letibot/deslop".into();
        s.owner = "cc@letibot".into();
        s
    }

    /// A card is the owner's to answer, not the run's to fail on: the run asks them, waits for
    /// the card, and goes back to waiting on the session.
    #[test]
    fn a_card_is_asked_of_the_owner_and_the_run_waits_for_it() {
        let s = prompt_spec("ask-ride");
        let mut told: Vec<(String, String)> = Vec::new();
        let mut waits = 0;
        let ride = ride_asks(
            &s,
            "s-1",
            (10, card("adj-1", "bash", "git reflog -20")),
            Instant::now() + Duration::from_secs(30),
            &mut |_, session, c| {
                told.push((session.to_string(), c.req_id.clone()));
                Ok(())
            },
            &|_, _, _| (0, String::new()),
            &mut |_| {
                waits += 1;
                (0, "done".into())
            },
        );
        match ride {
            Ride::Waited(0, said) => assert_eq!(said, "done"),
            other => panic!("the run rides the card out: {other:?}"),
        }
        assert_eq!(told, vec![("s-1".to_string(), "adj-1".to_string())]);
        assert_eq!(waits, 1, "back to waiting on the session once");
    }

    /// The only thing that ends a run over an open card is the run's own deadline, and the words
    /// say which ask went unanswered and who was asked.
    #[test]
    fn an_ask_nobody_answers_fails_at_the_deadline_and_names_it() {
        let s = prompt_spec("ask-deadline");
        let ride = ride_asks(
            &s,
            "s-1",
            (10, card("adj-4", "bash", "git reflog -20 --date=iso")),
            Instant::now() + Duration::from_secs(30),
            &mut |_, _, _| Ok(()),
            &|_, _, _| (30, String::new()),
            &mut |_| (0, "never reached".into()),
        );
        match ride {
            Ride::Unanswered(why) => {
                for want in [
                    "adj-4",
                    "git reflog -20 --date=iso",
                    "cc@letibot",
                    "deadline",
                ] {
                    assert!(why.contains(want), "{want} missing from: {why}");
                }
            }
            other => panic!("the run fails at the deadline over an open card: {other:?}"),
        }
    }

    /// One card is one ask, however many wakes it takes; two cards are two asks.
    #[test]
    fn every_card_is_asked_once_and_they_are_ridden_in_order() {
        let s = prompt_spec("ask-twice");
        let mut told: Vec<String> = Vec::new();
        let mut waits = 0;
        let ride = ride_asks(
            &s,
            "s-1",
            (10, card("adj-1", "bash", "git reflog")),
            Instant::now() + Duration::from_secs(30),
            &mut |_, _, c| {
                told.push(c.req_id.clone());
                Ok(())
            },
            &|_, _, _| (0, String::new()),
            &mut |_| {
                waits += 1;
                // The first card is said to be settled twice, then a second card, then the end.
                match waits {
                    1 => (10, card("adj-1", "bash", "git reflog")),
                    2 => (10, card("adj-2", "bash", "git worktree list")),
                    _ => (0, "done".into()),
                }
            },
        );
        match ride {
            Ride::Waited(0, said) => assert_eq!(said, "done"),
            other => panic!("both cards ridden out: {other:?}"),
        }
        assert_eq!(told, vec!["adj-1".to_string(), "adj-2".to_string()]);
    }

    /// An ask the room did not take is not swallowed: the deadline words say it never arrived.
    #[test]
    fn an_ask_the_room_refuses_is_said_when_the_run_fails() {
        let s = prompt_spec("ask-refused");
        let ride = ride_asks(
            &s,
            "s-1",
            (10, card("adj-7", "bash", "git remote -v")),
            Instant::now() + Duration::from_secs(30),
            &mut |_, _, _| Err("unknown addressee `cc@letibot`".to_string()),
            &|_, _, _| (30, String::new()),
            &mut |_| (0, "never reached".into()),
        );
        match ride {
            Ride::Unanswered(why) => {
                assert!(why.contains("cc@letibot"), "{why}");
                assert!(why.contains("unknown addressee"), "{why}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// A card with no id is nobody's to answer: the run says so instead of asking a question
    /// nobody can act on.
    #[test]
    fn a_card_that_names_no_id_is_asked_of_nobody() {
        let s = prompt_spec("ask-noid");
        let ride = ride_asks(
            &s,
            "s-1",
            (10, "{}".into()),
            Instant::now() + Duration::from_secs(30),
            &mut |_, _, _| panic!("a card with no id has nobody to ask"),
            &|_, _, _| (0, String::new()),
            &mut |_| (0, "never reached".into()),
        );
        match ride {
            Ride::Waited(20, why) => assert!(why.contains("no id"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// The words the owner reads: whose run, which session, what is stopped, the ladder it
    /// offers, how to answer, and when the run gives up.
    #[test]
    fn the_ask_names_the_row_the_session_and_how_to_answer() {
        let s = prompt_spec("ask-words");
        let c = Card::of(&card("adj-1", "bash", "git reflog -20")).expect("the card");
        let text = ask_words(&s, "s-1", &c);
        for want in [
            "letibot/deslop",
            "s-1",
            "git reflog -20",
            "adj-1",
            "allow_once",
            "deny",
            "leticode_answer",
            "cc@letibot",
        ] {
            assert!(text.contains(want), "{want} missing from: {text}");
        }
    }

    /// Through a real room: the owner's seat hears the ask, held as an ask, from the scheduler.
    #[test]
    fn the_room_carries_the_ask_to_the_owner_seat() {
        use letibot_room::{Event, Message, Room, Seat, Speaker, client::Client, server::Server};
        let dir = scratch("ask-room");
        let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
        let room = letibot_room::room_name(&server.name(), "");
        let (tx, rx) = std::sync::mpsc::channel::<Message>();
        let tx = std::sync::Mutex::new(tx);
        let owner = Client::connect_as(
            server.path(),
            Speaker::top_level("cc"),
            room,
            Seat::External,
            std::sync::Arc::new(|_: &Event| {}),
        )
        .expect("the owner connects");
        owner.on_chat(std::sync::Arc::new(move |m, _| {
            let _ = tx.lock().unwrap().send(m.clone());
        }));
        let mut s = prompt_spec("ask-room");
        s.owner = format!(
            "cc@{}",
            letibot_room::short_name(&letibot_room::host_name())
        );
        let c = Card::of(&card("adj-1", "bash", "git reflog -20")).expect("the card");
        ask_owner(server.path(), &s, "s-1", &c).expect("the room takes the ask");
        let m = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the owner hears the ask");
        // An ask is a message whose ref says it is one, and its row is what the owner answers.
        assert!(m.refs.iter().any(|r| r.kind == "ask"), "{}", m.line());
        assert!(m.author.starts_with("scheduler@"), "{}", m.author);
        assert!(
            m.to.as_deref().is_some_and(|t| t.starts_with("cc")),
            "{:?}",
            m.to
        );
        assert!(m.text.contains("adj-1"), "{}", m.text);
        assert!(m.text.contains("git reflog -20"), "{}", m.text);
        server.stop();
    }

    /// An owner no seat answers to cannot hold an ask, so the same words go to the host room as a
    /// blocker: the box is stopped on this, and a line nobody could address still says so.
    #[test]
    fn an_owner_that_is_not_a_seat_hears_the_ask_as_a_blocker() {
        use letibot_room::{
            Event, Message, Room, SayKind, Seat, Speaker, client::Client, server::Server,
        };
        let dir = scratch("ask-blocker");
        let server = Server::serve(&dir.join("room.sock"), Room::new()).expect("a room");
        let (tx, rx) = std::sync::mpsc::channel::<Message>();
        let tx = std::sync::Mutex::new(tx);
        let reader = Client::connect_as(
            server.path(),
            Speaker::top_level(letibot_room::OPERATOR),
            "",
            Seat::Operator,
            std::sync::Arc::new(|_: &Event| {}),
        )
        .expect("the operator's seat connects");
        reader.on_chat(std::sync::Arc::new(move |m, _| {
            let _ = tx.lock().unwrap().send(m.clone());
        }));
        let s = prompt_spec("ask-blocker");
        let c = Card::of(&card("adj-9", "bash", "git worktree list")).expect("the card");
        ask_owner(server.path(), &s, "s-1", &c).expect("the blocker is taken");
        let m = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the room hears the blocker");
        assert_eq!(m.say_kind(), SayKind::Blocker, "{}", m.line());
        assert!(m.text.contains("cc@letibot"), "{}", m.text);
        assert!(m.text.contains("adj-9"), "{}", m.text);
        server.stop();
    }
}
