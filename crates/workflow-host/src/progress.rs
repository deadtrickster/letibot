//! `progress.json`: where every node of a run stands, in one file in the run's own folder, written
//! by the host after each thing that happens. A terminal view, a script or a person can read it
//! without the journal, the board or the store, and without asking a session what it is doing.
//!
//! It is a picture, not a record: the journal is the truth, and this is folded from the same state
//! the driver holds. A node's `updated_ms` is when the journal says its outcome landed; a node that
//! has not ended carries the run's start, because that is the last the journal said about it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use letibot_workflow::{Outcome, Step};
use serde_json::{Value, json};

use crate::driver::words;
use crate::run::State;
use crate::{now_ms, write_atomic};

/// A node's line is read by a person in a terminal, not parsed.
const LINE_MAX: usize = 200;

/// Where the run's picture goes. Written after every record the driver makes; a run does not fail
/// because its picture could not be written, the same way it does not fail for an unwritable board.
pub trait Progress {
    fn write(&self, state: &State);
}

/// Writes nothing, for a workflow that asked for no file.
pub struct NoProgress;

impl Progress for NoProgress {
    fn write(&self, _state: &State) {}
}

impl Progress for Option<FileProgress> {
    fn write(&self, state: &State) {
        if let Some(file) = self {
            let _ = file.write(state);
        }
    }
}

/// One file in the run's own folder. Its name came from the manifest and was checked to be one
/// file name, so joining it cannot leave the folder.
pub struct FileProgress {
    path: PathBuf,
    host: String,
}

impl FileProgress {
    pub fn new(run_dir: &Path, name: &str, host: &str) -> FileProgress {
        FileProgress {
            path: run_dir.join(name),
            host: host.to_string(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, state: &State) -> Result<(), String> {
        write_atomic(
            &self.path,
            picture(state, &self.host).to_string().as_bytes(),
        )
    }
}

/// The document: the run, how it stands, and a node per step in the order the guest asked for them.
pub fn picture(state: &State, host: &str) -> Value {
    let mut ended_at: HashMap<&str, u64> = HashMap::new();
    for event in &state.history {
        ended_at.insert(event.key.as_str(), event.at_ms);
    }
    let nodes: Vec<Value> = state
        .steps
        .iter()
        .map(|step| {
            let at = ended_at
                .get(step.asked.key.as_str())
                .copied()
                .unwrap_or(state.started_ms);
            node(step, at)
        })
        .collect();
    let mut doc = json!({
        "schema": 1,
        "run": state.started.run,
        "workflow": state.started.workflow,
        "box": host,
        "state": run_state(state),
        "updated_ms": now_ms(),
        "nodes": nodes,
    });
    if let Some(why) = why(state) {
        doc["why"] = json!(why);
    }
    doc
}

fn run_state(state: &State) -> &'static str {
    match &state.ended {
        Some(crate::journal::Ended::Done { .. }) => "done",
        Some(crate::journal::Ended::Failed { .. }) => "failed",
        None if state.parked.is_some() => "parked",
        None => "running",
    }
}

fn why(state: &State) -> Option<&str> {
    match &state.ended {
        Some(crate::journal::Ended::Failed { why }) => Some(why),
        None => state.parked.as_deref(),
        _ => None,
    }
}

/// One step as a node: what it is, where it stands, and one line about it.
fn node(step: &crate::run::StepState, at: u64) -> Value {
    let kind = kind(step);
    let (state, session, model, line) = standing(step);
    json!({
        "key": step.asked.key,
        "kind": kind,
        "state": state,
        "session": session,
        "model": model,
        "last_line": line,
        // When this step's own attempt was handed to a runner, from the journal. A step still
        // waiting for a place has no time of its own, and says so rather than the run's.
        "started_ms": step.dispatched_ms,
        "updated_ms": at,
    })
}

/// `command` or `session`, in the one word both the picture and the read API use.
pub(crate) fn kind(step: &crate::run::StepState) -> &'static str {
    match &step.asked.step {
        Step::Command(_) => "command",
        Step::Session(_) => "session",
    }
}

/// Where one step stands, in the words every reader is given: `queued`, `running`, `done` or
/// `failed`, the session that answered and the model it answered on, and one line about it. The
/// picture and [`crate::view`] both read this, so a node cannot stand in one place and
/// somewhere else.
pub(crate) fn standing(step: &crate::run::StepState) -> (&'static str, String, String, String) {
    let kind = kind(step);
    match &step.outcome {
        None if step.attempts == 0 => ("queued", String::new(), String::new(), kind.to_string()),
        None => ("running", String::new(), String::new(), kind.to_string()),
        Some(Outcome::Session(r)) => (
            "done",
            r.session.clone(),
            r.model.clone(),
            // The answer as one line: what the session ended with, and all of it we are told.
            line(&r.answer.to_string()),
        ),
        Some(outcome) => (
            if matches!(outcome, Outcome::Error(_)) {
                "failed"
            } else {
                "done"
            },
            String::new(),
            String::new(),
            line(&words(outcome)),
        ),
    }
}

/// One line, cut where a terminal line would be cut anyway.
pub(crate) fn line(text: &str) -> String {
    let last = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if last.chars().count() <= LINE_MAX {
        return last.to_string();
    }
    let cut: String = last.chars().take(LINE_MAX).collect();
    format!("{cut}…")
}
