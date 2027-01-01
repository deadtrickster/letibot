//! `letibot workflow` - run a workflow compiled to wasm (docs/workflows.md). The run is this
//! process: its steps have the caller's authority, and ending it leaves a journal `resume` takes up.
//! `exec` is one step in a process of its own, started by the driver.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use letibot_workflow_host::board::StoreBoard;
use letibot_workflow_host::driver::{End, ProcessRunner, drive};
use letibot_workflow_host::grant::{FILE, Manifest};
use letibot_workflow_host::journal::Ended;
use letibot_workflow_host::progress::FileProgress;
use letibot_workflow_host::run::{New, Run, State, View, list};
use letibot_workflow_host::{root_in, step};

const USAGE: &str = "\
letibot workflow run [--manifest FILE] MODULE|NAME [ARGS...]
                              run a workflow; `run <id>` is the first line of stderr,
                              the result is JSON on stdout
letibot workflow resume RUN   take up a run whose process is gone
letibot workflow watch [RUN] [--once] [--json]
                              where a run stands, one line per step, redrawn as it changes
letibot workflow ls [--json]  every run on this box, newest first
letibot workflow install DIR  put a built workflow where its NAME finds it
  MODULE is a .wasm file. NAME is a folder holding NAME.wasm and workflow.toml, looked for in
  $LETIBOT_WORKFLOWS, in ./plugins/workflows, and in the box's library. What a workflow may run is
  `[grant]` in `workflow.toml` beside it, or in FILE.
  Exit: 0 done, 1 failed, 2 not run, 3 stopped without an end, 4 still running; only
  `watch --once` answers 4, about a run in flight (see `ls`).";

pub fn run(args: &[String]) -> ExitCode {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match words.as_slice() {
        [] | ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["run", "--manifest", file, module, rest @ ..] => start(module, Some(file), rest),
        ["run", module, rest @ ..] if !module.starts_with('-') => start(module, None, rest),
        ["resume", id] => root().and_then(|root| go(Run::open(&root, id)?)),
        ["watch", rest @ ..] => watch(rest),
        ["ls"] => ls(false),
        ["ls", "--json"] => ls(true),
        ["install", dir] => install(Path::new(dir)),
        ["exec", dir] => step::exec(Path::new(dir)).map(|()| ExitCode::SUCCESS),
        _ => Err(format!("not understood\n{USAGE}")),
    };
    done.unwrap_or_else(|why| {
        eprintln!("letibot workflow: {why}");
        ExitCode::from(2)
    })
}

/// The directory the runs and the board are in: `$LETIBOT_STORE` as the other verbs read it, else
/// this box's data directory. A store that is one file is answered with its folder.
fn store_dir() -> Result<PathBuf, String> {
    let named = std::env::var_os("LETIBOT_STORE").filter(|s| !s.is_empty());
    let Some(named) = named else {
        return letibot_paths::data_dir().ok_or_else(|| "no data directory: set HOME".into());
    };
    let named = std::path::absolute(&named).map_err(|e| format!("LETIBOT_STORE: {e}"))?;
    Ok(match named.parent() {
        Some(folder) if named.is_file() => folder.to_path_buf(),
        _ => named,
    })
}

fn root() -> Result<PathBuf, String> {
    store_dir().map(|d| root_in(&d))
}

fn start(module: &str, manifest: Option<&str>, args: &[&str]) -> Result<ExitCode, String> {
    let (module, beside) = locate(module)?;
    let bytes = std::fs::read(&module).map_err(|e| format!("{}: {e}", module.display()))?;
    let manifest = manifest.map_or_else(|| beside.join(FILE), PathBuf::from);
    let text = std::fs::read_to_string(&manifest).map_err(|e| {
        format!(
            "{}: {e}. A workflow runs under a manifest: put {FILE} beside the module, or name one \
             with --manifest",
            manifest.display()
        )
    })?;
    let folder = std::env::current_dir().map_err(|e| format!("this folder: {e}"))?;
    // Loaded before the run exists, so a module this host cannot run leaves nothing behind.
    letibot_plugins_rano::load_workflow(&module.display().to_string(), &bytes)?;
    let run = Run::create(
        &root()?,
        New {
            module: &bytes,
            manifest: &text,
            args: args.iter().map(|a| a.to_string()).collect(),
            folder: &folder,
        },
    )?;
    go(run)
}

/// Where a workflow is: a file is the module and its manifest belongs beside it; a NAME is a folder
/// with the module in it, in `$LETIBOT_WORKFLOWS`, in the checkout's `plugins/workflows`, or in the
/// box's library. A named folder without a built module says so: building is not this verb's job,
/// and running the wrong bytes is worse than running none.
fn locate(asked: &str) -> Result<(PathBuf, PathBuf), String> {
    let path = Path::new(asked);
    if path.is_file() {
        let beside = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        return Ok((path.to_path_buf(), beside));
    }
    if asked.contains('/') {
        return Err(format!("{}: no such module", path.display()));
    }
    let library = library()?;
    let mut places: Vec<PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("LETIBOT_WORKFLOWS").filter(|d| !d.is_empty()) {
        places.push(PathBuf::from(dir).join(asked));
    }
    places.push(PathBuf::from("plugins/workflows").join(asked));
    places.push(library.join(asked));
    for dir in &places {
        if !dir.is_dir() {
            continue;
        }
        return match module_in(dir, asked) {
            Some(module) => Ok((module, dir.clone())),
            None => Err(format!(
                "{} has no built module: build it into {} first",
                dir.display(),
                dir.join(format!("{asked}.wasm")).display()
            )),
        };
    }
    Err(format!(
        "no workflow `{asked}`: not a file, and no folder of that name in $LETIBOT_WORKFLOWS, \
         ./plugins/workflows or {}",
        library.display()
    ))
}

/// The module of a named workflow: `NAME.wasm`, then the same name with `_` for the `-` a crate's
/// name cannot hold - which is what `cargo build` leaves behind, so it is what a folder of built
/// bytes holds - then `module.wasm` when the folder keeps that name.
fn module_in(dir: &Path, name: &str) -> Option<PathBuf> {
    [
        format!("{name}.wasm"),
        format!("{}.wasm", name.replace('-', "_")),
        "module.wasm".into(),
    ]
    .iter()
    .map(|f| dir.join(f))
    .find(|p| p.is_file())
}

/// The box's library of workflows: where `install` puts one so its name finds it from anywhere.
fn library() -> Result<PathBuf, String> {
    Ok(store_dir()?.join("workflows").join("library"))
}

/// Put a built workflow in the library under the name its own manifest gives it: the module and
/// `workflow.toml`, and nothing else. The bytes are built elsewhere, by whoever has a toolchain.
fn install(from: &Path) -> Result<ExitCode, String> {
    let text = std::fs::read_to_string(from.join(FILE))
        .map_err(|e| format!("{}: {e}", from.join(FILE).display()))?;
    let manifest = Manifest::parse(&text)?;
    let module = module_in(from, &manifest.name).ok_or_else(|| {
        format!(
            "{} has no built module for `{}`: build it first",
            from.display(),
            manifest.name
        )
    })?;
    let into = library()?.join(&manifest.name);
    std::fs::create_dir_all(&into).map_err(|e| format!("{}: {e}", into.display()))?;
    let wasm = into.join(format!("{}.wasm", manifest.name));
    std::fs::copy(&module, &wasm).map_err(|e| format!("{}: {e}", wasm.display()))?;
    std::fs::write(into.join(FILE), &text)
        .map_err(|e| format!("{}: {e}", into.join(FILE).display()))?;
    println!("{} -> {}", wasm.display(), manifest.purpose);
    Ok(ExitCode::SUCCESS)
}

fn go(mut run: Run) -> Result<ExitCode, String> {
    let here = letibot_paths::data_dir().ok_or("no data directory: set HOME")?;
    let module = letibot_plugins_rano::load_workflow(&run.manifest.name, &run.module)?;
    let host = letibot_room::id::seat_host(&here);
    let board = StoreBoard::new(store_dir()?, &host);
    // The run's own picture, in its own folder, for as long as the workflow asked for one.
    let progress = run
        .manifest
        .grant
        .progress
        .as_ref()
        .map(|name| FileProgress::new(&run.dir, name, &host));
    let mut runner = ProcessRunner::new(vec!["workflow".into(), "exec".into()]);
    // First, before a step of any kind, and on stderr where the result is not: the id is what
    // `watch` and `resume` take, and the run worth reading from a second window is one still going.
    eprintln!("run {}", run.id());
    eprintln!("  in {}", run.dir.display());
    eprintln!("may run: {}", or_nothing(&run.manifest.grant.exec));
    if let Some(models) = &run.manifest.grant.session {
        eprintln!("may ask a session: {}", session_words(models));
    }
    let end = drive(
        &mut run,
        &*module,
        &mut runner,
        &board,
        &progress,
        &mut |line| {
            eprintln!("  {line}");
        },
    )?;
    Ok(match end {
        End::Done(result) => {
            println!("{result}");
            ExitCode::SUCCESS
        }
        End::Failed(why) => {
            eprintln!("failed: {why}");
            ExitCode::from(1)
        }
        End::Parked(why) => {
            eprintln!("stopped: {why}");
            ExitCode::from(3)
        }
    })
}

/// Where a run stands, one line per step, read from the run's own `progress.json`. The journal
/// decides whether the run is still going; the picture says what each step is doing. The block is
/// printed again whenever the picture changes, and nothing is cleared or moved, so it reads the
/// same in a plain window, in a pipe, and in a log.
///
/// Every read is a reader's: no lock, nothing written. The driver holds the run's lock for as long
/// as it drives, so a watcher that asked for it could only read a run that had already stopped.
fn watch(args: &[&str]) -> Result<ExitCode, String> {
    let mut once = false;
    let mut as_json = false;
    let mut asked = None;
    for word in args {
        match *word {
            "--once" => once = true,
            "--json" => as_json = true,
            other if !other.starts_with('-') && asked.is_none() => asked = Some(other),
            other => return Err(format!("`{other}` is not a word of `watch`\n{USAGE}")),
        }
    }
    let root = root()?;
    let id = match asked {
        Some(id) => id.to_string(),
        None => list(&root)
            .first()
            .map(|r| r.id.clone())
            .ok_or("no run on this box to watch")?,
    };
    let name = View::peek(&root, &id)?
        .manifest
        .grant
        .progress
        .clone()
        .ok_or_else(|| {
            format!(
                "the workflow of run `{id}` grants no `progress` file, so there is nothing to \
                 watch; `ls` says how the run stands"
            )
        })?;
    let mut last = String::new();
    loop {
        // Read again each time, and read-only: the journal is what says whether the run is still
        // moving, and the picture is only what the driver wrote about it.
        let view = View::peek(&root, &id)?;
        let (state, why) = standing(&view.state);
        let text = std::fs::read_to_string(view.dir.join(&name)).unwrap_or_default();
        if once || text != last {
            if as_json {
                let doc = serde_json::from_str::<serde_json::Value>(text.trim())
                    .unwrap_or(serde_json::Value::Null);
                println!("{doc}");
            } else if text.trim().is_empty() {
                println!("{id}  {state}  no picture written yet");
            } else {
                print!("{}", drawn(&id, &text, state, &why));
            }
            std::io::Write::flush(&mut std::io::stdout())
                .map_err(|e| format!("writing the view: {e}"))?;
            last.clone_from(&text);
        }
        if once || state != "running" {
            return Ok(match state {
                "done" => ExitCode::SUCCESS,
                "failed" => ExitCode::from(1),
                // Only `--once` reaches here with the run going, and a run in flight has not
                // stopped: answering 3 would tell a script the run ended when it is still moving.
                "running" => ExitCode::from(4),
                _ => ExitCode::from(3),
            });
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// The picture as a block: the run, and one line per step — its state, what answered it, how long
/// it has taken, and the key the workflow gave it, which for a reviewer is the row it reads.
fn drawn(id: &str, text: &str, state: &str, why: &str) -> String {
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(text) else {
        return format!("{id}  {state}  its progress file is not JSON I can read\n");
    };
    let nodes = doc["nodes"].as_array().cloned().unwrap_or_default();
    let counted = |want: &str| {
        nodes
            .iter()
            .filter(|n| n["state"] == serde_json::json!(want))
            .count()
    };
    let (done, failed) = (counted("done"), counted("failed"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default();
    let mut out = format!(
        "{id}  {}  {state}  {done}/{} done{}\n",
        doc["workflow"].as_str().unwrap_or("?"),
        nodes.len(),
        if failed == 0 {
            String::new()
        } else {
            format!(", {failed} failed")
        },
    );
    for node in &nodes {
        let where_ = node["state"].as_str().unwrap_or("?");
        let model = node["model"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or("-");
        let took = match (node["started_ms"].as_u64(), where_) {
            (None, _) => "-".to_string(),
            (Some(from), "running") => elapsed(now.saturating_sub(from)),
            (Some(from), _) => elapsed(
                node["updated_ms"]
                    .as_u64()
                    .unwrap_or(from)
                    .saturating_sub(from),
            ),
        };
        out.push_str(&format!(
            "  {where_:<8} {model:<14} {took:>7}  {}\n",
            node["key"].as_str().unwrap_or("?")
        ));
    }
    if !why.is_empty() {
        out.push_str(&format!("  {why}\n"));
    }
    out
}

/// A span in the words a person reads off a screen: `9s`, `4m12s`, `1h02m`.
fn elapsed(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

fn or_nothing(programs: &[String]) -> String {
    if programs.is_empty() {
        "nothing".into()
    } else {
        programs.join(", ")
    }
}

/// An empty list of models is not "no session": it is the box's own default, and only that.
fn session_words(models: &[String]) -> String {
    if models.is_empty() {
        "the box's default model".into()
    } else {
        models.join(", ")
    }
}

/// How a run stands, and why where there is a reason.
fn standing(state: &State) -> (&'static str, String) {
    match (&state.ended, &state.parked) {
        (Some(Ended::Done { .. }), _) => ("done", String::new()),
        (Some(Ended::Failed { why }), _) => ("failed", why.clone()),
        (None, Some(why)) => ("stopped", why.clone()),
        (None, None) if state.driver.alive() => ("running", String::new()),
        (None, None) => ("interrupted", "its process is gone; resume it".into()),
    }
}

fn ls(json: bool) -> Result<ExitCode, String> {
    let runs = list(&root()?);
    if json {
        let rows: Vec<serde_json::Value> = runs
            .iter()
            .map(|r| match &r.state {
                Ok(s) => {
                    let (state, why) = standing(s);
                    serde_json::json!({
                        "run": r.id,
                        "workflow": s.started.workflow,
                        "state": state,
                        "why": why,
                        "started_ms": s.started_ms,
                        "steps": s.steps.len(),
                        "steps_ended": s.history.len(),
                    })
                }
                Err(why) => serde_json::json!({"run": r.id, "state": "unreadable", "why": why}),
            })
            .collect();
        println!("{}", serde_json::json!({ "runs": rows }));
        return Ok(ExitCode::SUCCESS);
    }
    if runs.is_empty() {
        println!("no runs on this box");
    }
    for r in &runs {
        match &r.state {
            Ok(s) => {
                let (state, why) = standing(s);
                println!(
                    "{:<44} {state:<11} {}/{} steps  {why}",
                    r.id,
                    s.history.len(),
                    s.steps.len()
                );
            }
            Err(why) => println!("{:<44} unreadable  {why}", r.id),
        }
    }
    Ok(ExitCode::SUCCESS)
}
