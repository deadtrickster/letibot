//! The one fold a run's directory gets for a reader: the run's own DAG, where each node stands, and
//! the evidence behind it. The CLI, the head's pane and `GET /v1/workflows` all render this, so the
//! counts a person reads are computed in one place and cannot disagree with each other — the way
//! the run page's header, bar and rows could disagree when each stated its own totals.
//!
//! It is a reader: it never takes a run's lock and never writes. A run going on is exactly what is
//! worth looking at, and the driver's lock is what a reader may not ask for.
//!
//! The DAG is not a graph the workflow declared. A step's `after` is the set of steps whose results
//! the guest had already read when it asked ([`letibot_workflow::Scheduled`]) — the dependency the
//! code actually had. The host schedules from readiness and never from these edges; they exist for
//! the reader, and they are what a page lays a run out by.

use std::path::{Path, PathBuf};

use letibot_workflow::{ErrorKind, Outcome, Step};
use serde_json::{Value, json};

use crate::driver::words;
use crate::grant::{FILE, Manifest};
use crate::journal::Trigger;
use crate::progress;
use crate::run::{Listed, State, StepState, list};
use crate::step::{self, Seen};
use crate::{Proc, now_ms};

/// A log tail's worth of a step's own output. More than this is a file a reader opens, not a field
/// in a document: a command's whole stdout is on disk and can be many megabytes.
const TAIL: u64 = 8 * 1024;
/// The longest answer inlined as JSON. A reviewer's reason is the artefact, so it travels whole up
/// to this; past it the reader has the file and the byte count.
const ANSWER_MAX: usize = 64 * 1024;
/// What the step route shows of a log when the reader asked for no window: the start of it.
const WINDOW: u64 = 128 * 1024;

/// Every run under `root` (the folder that holds `runs/`) as list rows, newest first — the run that
/// started most recently at the top, which is the only clock a listing has that a person reads as
/// "newest".
pub fn rows(root: &Path, host: &str) -> Vec<Value> {
    rows_at(root, host, now_ms())
}

/// [`rows`] with the clock fixed, so a test can pin a run that is still going.
pub fn rows_at(root: &Path, host: &str, at: u64) -> Vec<Value> {
    let mut out: Vec<Value> = list(root).iter().map(|l| row(l, host, at)).collect();
    let started = |v: &Value| v["started_ms"].as_u64().unwrap_or(0);
    out.sort_by(|a, b| {
        started(b).cmp(&started(a)).then(
            b["run"]
                .as_str()
                .unwrap_or_default()
                .cmp(a["run"].as_str().unwrap_or_default()),
        )
    });
    out
}

/// One run as a list row: what it is, how it stands, how long it took, and the node it stopped on.
/// The journal has already been read by [`list`]; this reads the manifest and nothing else.
pub fn row(listed: &Listed, host: &str, at: u64) -> Value {
    let dir = listed.dir.clone();
    let Ok(state) = &listed.state else {
        // Not a made-up name and not a silent row: the workflow is unknown, the sentence says why,
        // and the only clock left is the folder's own.
        let when = dir_modified_ms(&dir);
        return json!({
            "run": listed.id,
            "workflow": "unknown workflow",
            "purpose": "",
            "state": "unreadable",
            "why": listed.state.as_ref().err().cloned().unwrap_or_default(),
            "box": host,
            "folder": "",
            "trigger": trigger_json(&Trigger::default()),
            "started_ms": when,
            "updated_ms": when,
            "took_ms": null,
            "steps": 0, "done": 0, "running": 0, "queued": 0, "failed": 0,
            "stopped_on": null,
            "driver": {"pid": 0, "start": 0, "alive": false},
            "files": files(&dir, None),
        });
    };
    let (steps, done, running, queued, failed) = count(&dir, state);
    let (state_word, why) = standing(state);
    let is_alive = alive(state);
    json!({
        "run": state.started.run,
        "workflow": state.started.workflow,
        "purpose": manifest(&dir).map_or_else(|_| String::new(), |m| m.purpose),
        "state": state_word,
        "why": why,
        "box": host,
        "folder": state.started.folder,
        "trigger": trigger_json(&state.started.trigger),
        "started_ms": state.started_ms,
        "updated_ms": state.last_ms,
        "took_ms": took_ms(state, at, is_alive),
        "steps": steps, "done": done, "running": running, "queued": queued, "failed": failed,
        "stopped_on": stopped_on(&dir, state),
        "driver": proc_json(state.driver, is_alive),
        "files": files(&dir, manifest(&dir).ok().and_then(|m| m.grant.progress)),
    })
}

/// One run whole: every list key, the DAG as its nodes and edges, the grant, the args as given, and
/// each node's evidence — the commands, the exits, the timings, the sessions and where the logs are.
pub fn detail(root: &Path, id: &str, host: &str) -> Result<Value, String> {
    detail_at(root, id, host, now_ms())
}

/// [`detail`] with the clock fixed.
pub fn detail_at(root: &Path, id: &str, host: &str, at: u64) -> Result<Value, String> {
    let view = crate::run::View::peek(root, id)?;
    let state = &view.state;
    let ended = ended_at(state);
    let nodes: Vec<Value> = state
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| node(&view.dir, i, s, ended.get(s.asked.key.as_str()).copied()))
        .collect();
    // Derived from the nodes' own `after`, in the same order and from the same values, so the two
    // lists cannot state two different graphs.
    let edges: Vec<Value> = state
        .steps
        .iter()
        .flat_map(|s| {
            s.asked
                .after
                .iter()
                .map(move |from| json!({ "from": from, "to": s.asked.key }))
        })
        .collect();
    let mut out = row(
        &Listed {
            id: id.into(),
            dir: view.dir.clone(),
            state: Ok(state.clone()),
        },
        host,
        at,
    );
    out["args"] = json!(state.started.args);
    out["grant"] =
        match Manifest::parse(&std::fs::read_to_string(view.dir.join(FILE)).unwrap_or_default()) {
            Ok(m) => json!({
                "exec": m.grant.exec,
                // `null` is the grant saying no session at all; `[]` allows one on the box's own model.
                "session": m.grant.session,
            }),
            Err(_) => Value::Null,
        };
    out["module_sha256"] = json!(state.started.module_sha256);
    out["manifest_sha256"] = json!(state.started.manifest_sha256);
    out["nodes"] = json!(nodes);
    out["edges"] = json!(edges);
    out["result"] = match &state.ended {
        Some(crate::journal::Ended::Done { result }) => result.clone(),
        _ => Value::Null,
    };
    Ok(out)
}

/// Is there a run directory of that name? A route asks this before it folds one, so "no run of
/// that name" and "a run whose journal will not read" stay two different answers.
pub fn has_run(root: &Path, id: &str) -> bool {
    crate::run::run_dir(root, id).is_ok()
}

/// Is `key` one of a run's steps? `false` for a run that will not read: the caller has already
/// said what is wrong with it.
pub fn has_step(root: &Path, id: &str, key: &str) -> bool {
    crate::run::View::peek(root, id).is_ok_and(|v| v.state.step(key).is_some())
}

/// One step whole, with its logs as a byte window: `?start=&end=` bound `stdout`, and what is not
/// shown is named by its size and its `more`, the way a log viewer says "0 B to 128 KB of 161 KB".
pub fn step_detail(
    root: &Path,
    id: &str,
    key: &str,
    start: Option<u64>,
    end: Option<u64>,
) -> Result<Value, String> {
    let view = crate::run::View::peek(root, id)?;
    let index = view
        .state
        .step(key)
        .ok_or_else(|| format!("{id}: no step `{key}` in this run"))?;
    let step = &view.state.steps[index];
    let ended = ended_at(&view.state);
    let mut out = node(&view.dir, index, step, ended.get(key).copied());
    let dir_of = step_dir(&view.dir, index, step.attempts.max(1));
    let bytes = file_bytes(&dir_of.join("stdout"));
    let from = start.unwrap_or(0).min(bytes);
    let to = end.unwrap_or(from + WINDOW).clamp(from, from + WINDOW);
    out["logs"] = json!({
        "stdout": window(&dir_of.join("stdout"), from, to),
        "stderr": window(&dir_of.join("stderr"), 0, TAIL),
        "answer": window(&dir_of.join("answer"), 0, ANSWER_MAX as u64),
        "summary": file_json(&dir_of.join("summary.json")),
        "result": file_json(&dir_of.join("result.json")),
        "spec": file_json(&dir_of.join("spec.json")),
        "runner_log": file_json(&dir_of.join("runner.log")),
    });
    Ok(out)
}

/// One node: where it stands, how long it took, and the evidence behind it. The state words and the
/// one-line account are the picture's own ([`progress::standing`]), so a node cannot stand one way
/// in `progress.json` and another way here — with the one case a picture cannot see, which is a step
/// the journal says was handed over and nothing answered ([`Seen::Lost`]).
fn node(dir: &Path, index: usize, step: &StepState, ended_ms: Option<u64>) -> Value {
    let kind = progress::kind(step);
    let (_, session, model, last_line) = progress::standing(step);
    let dir_of = step_dir(dir, index, step.attempts.max(1));
    let seen = step::look(&dir_of);
    let lost = step.outcome.is_none() && seen == Seen::Lost;
    let state = step_state(dir, index, step);
    let (error, why) = match &step.outcome {
        Some(Outcome::Error(e)) => (error_word(e.error).to_string(), e.why.clone()),
        _ if lost => (
            error_word(ErrorKind::UnknownOutcome).to_string(),
            LOST.to_string(),
        ),
        _ => (String::new(), String::new()),
    };
    json!({
        "key": step.asked.key,
        "label": step.asked.label,
        "kind": kind,
        "state": state,
        // The house colour for the node, so the CLI, the pane and the page colour one node one way:
        // idle for a step not asked for yet, live for one going, good for one that did its work,
        // bad for one that did not. A command that exited non-zero is a *result* to the workflow
        // and a problem to a reader, and it is drawn bad.
        "tone": tone(state, step),
        "after": step.asked.after,
        "model": model,
        "session": session,
        "attempts": step.attempts,
        // When this step's own attempt was handed to a runner, and when the journal said it ended.
        // A step that never ran has no time of its own to report; a step going has no end, and a
        // page that wants a running clock ticks `started_ms` itself.
        "started_ms": step.dispatched_ms,
        "ended_ms": ended_ms,
        "took_ms": ended_ms
            .zip(step.dispatched_ms)
            .map(|(e, s)| e.saturating_sub(s)),
        "last_line": if lost { LOST.to_string() } else { last_line },
        "error": error,
        "why": why,
        "evidence": evidence(dir, &dir_of, step, &seen),
    })
}

/// What a step the driver died on says to a reader, and why a page needs no other word for it.
const LOST: &str = "its runner is gone and it left no result";

/// Where one step stands to a reader: the picture's own word ([`progress::standing`]), with the one
/// case a picture written by the driver cannot see — a step whose runner took it, left no result and
/// is gone. That is not `running`: nothing is running it. It is `failed`, and its `error` says
/// `outcome_unknown`, which is the word a driver writes when it takes such a step up.
///
/// This is the only place a step's state is decided, so a row's counts, a node and the node a run
/// stopped on are the same word for the same step.
fn step_state(dir: &Path, index: usize, step: &StepState) -> &'static str {
    let word = progress::standing(step).0;
    if word == "running" && step::look(&step_dir(dir, index, step.attempts.max(1))) == Seen::Lost {
        "failed"
    } else {
        word
    }
}

/// The colour a node is drawn in. Four of the five house colours: a node is never merely `odd`,
/// which is a word for a result a workflow declares, not for a step.
fn tone(state: &str, step: &StepState) -> &'static str {
    match state {
        "queued" => "idle",
        "running" => "live",
        "failed" => "bad",
        // Done. A command's non-zero exit is a problem for the reader even though it is a result.
        _ => {
            if matches!(&step.outcome, Some(Outcome::Command(r)) if r.exit != 0) {
                "bad"
            } else {
                "good"
            }
        }
    }
}

/// What a node did and where its words are: the request as asked, the exit, the byte counts, the
/// tails, and the paths — the paths relative to the run's folder, so one document says the same
/// thing whoever reads it and wherever the store is.
fn evidence(run: &Path, dir_of: &Path, step: &StepState, seen: &Seen) -> Value {
    let request = match &step.asked.step {
        Step::Command(c) => json!({
            "kind": "command",
            "argv": c.argv,
            "command": c.argv.join(" "),
            "cwd": c.cwd,
            "deadline_s": c.deadline_s,
            "idempotent": c.idempotent,
        }),
        Step::Session(s) => json!({
            "kind": "session",
            "prompt": s.prompt,
            "model": s.model,
            "cwd": s.cwd,
            "deadline_s": s.deadline_s,
            // The shape the answer was checked against, when the step asked for one.
            "schema": s.schema,
        }),
    };
    let (exit, truncated, answer, answer_truncated) = match step.outcome.as_ref() {
        Some(Outcome::Command(r)) => (json!(r.exit), json!(r.truncated), Value::Null, json!(false)),
        Some(Outcome::Session(r)) => {
            let whole = r.answer.to_string();
            let over = whole.len() > ANSWER_MAX;
            (
                Value::Null,
                json!(false),
                if over {
                    // A cut here is a cut of the serialised text, so the page shows what was kept
                    // and says it kept only that much.
                    Value::String(whole.chars().take(ANSWER_MAX).collect())
                } else {
                    r.answer.clone()
                },
                json!(over),
            )
        }
        _ => (Value::Null, json!(false), Value::Null, json!(false)),
    };
    json!({
        "attempt": step.attempts.max(1),
        "request": request,
        // What the step's own directory says right now. `lost` is a step that was started, left no
        // result and has nothing running — which is what a dead driver looks like from the outside.
        "seen": match seen {
            Seen::Unclaimed => "unclaimed",
            Seen::Running(_) => "running",
            Seen::Ended(_) => "ended",
            Seen::Lost => "lost",
        },
        "runner": match seen {
            Seen::Running(Some(p)) => proc_json(*p, true),
            _ => Value::Null,
        },
        "exit": exit,
        "truncated": truncated,
        "answer": answer,
        "answer_truncated": answer_truncated,
        // The numbers a session left behind: the rounds, tool calls and tokens behind one answer.
        "session": summary(&dir_of.join("summary.json")),
        "files": {
            "dir": rel(dir_of, run),
            "stdout": file_json(&dir_of.join("stdout")),
            "stderr": file_json(&dir_of.join("stderr")),
            "answer": file_json(&dir_of.join("answer")),
            "summary": file_json(&dir_of.join("summary.json")),
            "result": file_json(&dir_of.join("result.json")),
            "spec": file_json(&dir_of.join("spec.json")),
        },
    })
}

/// A file as a reader sees it: its name, how big it is, and its tail. Absent is `null`, so a page
/// does not draw a link to a file that is not there.
fn file_json(path: &Path) -> Value {
    let Ok(meta) = std::fs::metadata(path) else {
        return Value::Null;
    };
    json!({
        "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "bytes": meta.len(),
        "tail": tail(path, TAIL),
    })
}

/// A byte window of one file: what is shown, out of how much, and whether there is more to the
/// right. `null` when the file is not there.
fn window(path: &Path, start: u64, end: u64) -> Value {
    let Ok(all) = std::fs::read(path) else {
        return Value::Null;
    };
    let to = (end as usize).min(all.len());
    let from = (start as usize).min(to);
    json!({
        "name": path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        "bytes": all.len(),
        "start": from,
        "end": to,
        "text": String::from_utf8_lossy(&all[from..to]),
        "more": to < all.len(),
    })
}

/// The last bytes of a file, as text. A file that is not there reads as nothing.
fn tail(path: &Path, want: u64) -> String {
    let Ok(all) = std::fs::read(path) else {
        return String::new();
    };
    let from = (all.len() as u64).saturating_sub(want) as usize;
    String::from_utf8_lossy(&all[from..]).into_owned()
}

fn file_bytes(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// The numbers a session left behind, in the words a reader asks for. `null` when the step never
/// got to write them.
fn summary(path: &Path) -> Value {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Value::Null;
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return Value::Null;
    };
    let n = |k: &str| v.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "session": n("session"),
        "status": n("status"),
        "rounds": n("rounds"),
        "tool_calls": n("tool_calls"),
        "model_calls": n("model_calls"),
        "prompt_tokens": n("prompt_tokens"),
        "cached_tokens": n("cached_tokens"),
        "output_tokens": n("output_tokens"),
        "wall_ms": n("wall_ms"),
    })
}

/// `running`, `done`, `failed`, `stopped` or `interrupted`. A journal that says the run ended says
/// how. One that says it was parked has a reason. One with neither and no live driver is a run
/// whose process is gone, which is not the same fact as a stop and does not borrow its word.
pub fn run_state(state: &State, alive: bool) -> &'static str {
    match &state.ended {
        Some(crate::journal::Ended::Done { .. }) => "done",
        Some(crate::journal::Ended::Failed { .. }) => "failed",
        None if state.parked.is_some() => "stopped",
        None if !alive => "interrupted",
        None => "running",
    }
}

/// Why a run is not going: its failure, its park, or the next move being a person's.
fn why(state: &State, alive: bool) -> String {
    match &state.ended {
        Some(crate::journal::Ended::Failed { why }) => why.clone(),
        None if state.parked.is_some() => state.parked.clone().unwrap_or_default(),
        None if !alive => "its process is gone; resume it".into(),
        _ => String::new(),
    }
}

/// How a run stands and why, where there is a reason: the fold the CLI's `watch` and `ls` and the
/// read API all use, so a run cannot be `interrupted` to one reader and `running` to another.
///
/// `progress.json` calls the parked case `parked`: that word is the driver's own, written while it
/// was still here to say it. A reader has one word the driver cannot write for itself —
/// `interrupted`, which is only ever true of a run somebody else is looking at.
pub fn standing(state: &State) -> (&'static str, String) {
    let alive = alive(state);
    (run_state(state, alive), why(state, alive))
}

/// `steps, done, running, queued, failed` — one pass over the steps, each one worded by
/// [`step_state`], so the counts on a row are the nodes a person can click and not a second count.
fn count(dir: &Path, state: &State) -> (usize, usize, usize, usize, usize) {
    let (mut done, mut running, mut queued, mut failed) = (0, 0, 0, 0);
    for (i, s) in state.steps.iter().enumerate() {
        match step_state(dir, i, s) {
            "failed" => failed += 1,
            "done" => done += 1,
            "queued" => queued += 1,
            _ => running += 1,
        }
    }
    (state.steps.len(), done, running, queued, failed)
}

/// The node a run stopped on: the last one that went wrong, or the one it is waiting on now. It is
/// what a line about a run that did not finish points at.
fn stopped_on(dir: &Path, state: &State) -> Value {
    let numbered: Vec<(usize, &StepState)> = state.steps.iter().enumerate().collect();
    let bad = numbered
        .iter()
        .rev()
        .find(|(i, s)| step_state(dir, *i, s) == "failed");
    let found = match bad {
        Some((i, s)) => Some((*i, *s)),
        None => numbered
            .iter()
            .find(|(i, s)| step_state(dir, *i, s) == "running")
            .map(|(i, s)| (*i, *s)),
    };
    let Some((index, step)) = found else {
        return Value::Null;
    };
    json!({
        "key": step.asked.key,
        "kind": progress::kind(step),
        "state": step_state(dir, index, step),
        "words": step
            .outcome
            .as_ref()
            .map(words)
            .unwrap_or_else(|| step.asked.step.words()),
    })
}

/// The store's error kind in the one word a reader is given everywhere — the page, the CLI, this
/// JSON. A step that answered the wrong shape is `no_valid_answer`: no verdict was written, and the
/// next run asks again. A grant refusal keeps its own word and says what refused, because the
/// store's bare `refused` reads as a judgement about the work.
fn error_word(e: ErrorKind) -> &'static str {
    match e {
        ErrorKind::Failed => "failed",
        ErrorKind::Deadline => "deadline",
        ErrorKind::Refused => "refused_by_grant",
        ErrorKind::BadAnswer => "no_valid_answer",
        ErrorKind::UnknownOutcome => "outcome_unknown",
    }
}

/// How long the run took. An ended run took what its journal says. A run whose driver is gone took
/// the time up to its last record and no more: a run that died six hours ago is not six hours long.
fn took_ms(state: &State, at: u64, alive: bool) -> u64 {
    let to = if state.ended.is_some() || !alive {
        state.last_ms
    } else {
        at
    };
    to.saturating_sub(state.started_ms)
}

/// When each step's outcome landed, from the journal's own clock.
fn ended_at(state: &State) -> std::collections::HashMap<&str, u64> {
    state
        .history
        .iter()
        .map(|e| (e.key.as_str(), e.at_ms))
        .collect()
}

fn trigger_json(t: &Trigger) -> Value {
    json!({
        "kind": t.kind(),
        "command": t.command,
        "session": t.session,
    })
}

fn proc_json(p: Proc, alive: bool) -> Value {
    json!({ "pid": p.pid, "start": p.start, "alive": alive })
}

/// Is the driver still the process the journal named? Measured at the read, because "is it going"
/// is a fact about now and is not journaled.
fn alive(state: &State) -> bool {
    state.driver.alive()
}

/// The run's own files. The directory is absolute because a person opens it; the rest are names
/// inside it, so nothing here depends on where the store is.
fn files(dir: &Path, progress: Option<String>) -> Value {
    json!({
        "dir": dir.display().to_string(),
        "journal": "journal.ndjson",
        "steps": "steps",
        "manifest": FILE,
        "module": "module.wasm",
        "progress": progress,
    })
}

fn manifest(dir: &Path) -> Result<Manifest, String> {
    let text = std::fs::read_to_string(dir.join(FILE))
        .map_err(|e| format!("{}: {e}", dir.join(FILE).display()))?;
    Manifest::parse(&text)
}

fn step_dir(run: &Path, index: usize, attempt: u32) -> PathBuf {
    run.join("steps").join(format!("{index}-{attempt}"))
}

/// A path as the run's own folder sees it, so a document names its files without naming the store.
fn rel(path: &Path, run: &Path) -> String {
    path.strip_prefix(run)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// A folder's mtime, for the one case that needs it: a run whose journal will not parse has no
/// start, and the folder is all that is left to say when it was.
fn dir_modified_ms(dir: &Path) -> u64 {
    std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .map(|t| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        })
        .unwrap_or(0)
}
