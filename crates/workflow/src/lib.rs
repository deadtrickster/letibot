//! The workflow contract (`docs/design/wasm-workflows.md`): what the host hands a workflow and what
//! it answers, one JSON document each way. The guest does no I/O; it asks for steps, and it is
//! called again with every outcome so far. [`guest`] is the SDK that does the replay.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod guest;

/// The contract version every input carries. A result may gain fields under one version; a request
/// may not, because a host that ignored a field would skip work in silence.
pub const V: u32 = 1;

/// The one export of a workflow module.
pub const HOOK: &str = "workflow_run";

/// The largest document a guest takes or answers: `letibot-guest-abi`'s two arenas.
pub const GUEST_MAX: usize = 1 << 20;

/// One call of the guest: who it is, what it was started with, and what has happened so far.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunInput {
    pub v: u32,
    pub run: String,
    pub workflow: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Every outcome, in the order the journal holds them. The replay feeds them in this order.
    #[serde(default)]
    pub history: Vec<Event>,
}

/// One outcome of the history. `digest` is the request it answers, so a replay that asks for
/// something else under the same key is caught.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub key: String,
    pub digest: String,
    pub at_ms: u64,
    pub outcome: Outcome,
}

/// A request: one step kind each. An unknown kind or field fails to parse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Step {
    Command(CommandSpec),
}

/// A program to run on this box, with no shell in between.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    pub argv: Vec<String>,
    /// Where it runs, from the run's own folder when relative; that folder when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub deadline_s: u32,
    /// Whether the host may run it again when it cannot tell how the first try ended.
    #[serde(default)]
    pub idempotent: bool,
}

impl Step {
    /// The request's identity: FNV-1a over its JSON. It tells a changed request from the same one;
    /// it is no defence against somebody who writes the journal.
    pub fn digest(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        let hash = json.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
        });
        format!("{hash:016x}")
    }

    /// The request in a few words, for a person.
    pub fn words(&self) -> String {
        match self {
            Step::Command(c) => c.argv.join(" "),
        }
    }
}

/// How a step ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    Command(CommandResult),
    Error(StepError),
}

/// A command that ran to its end. A non-zero exit is a result, not an error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandResult {
    /// The exit code, or 128 plus the signal that ended it.
    pub exit: i32,
    pub stdout: String,
    /// Whether `stdout` is only the beginning; the step's directory has the rest.
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub stderr_tail: String,
    #[serde(default)]
    pub elapsed_ms: u64,
}

/// A step the host could not bring to a result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepError {
    pub error: ErrorKind,
    pub why: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// It did not start.
    Failed,
    /// It was stopped at its deadline. What it did before that stands.
    Deadline,
    /// It is outside the workflow's grant, and was not run.
    Refused,
    /// It started, and nothing can say how it ended. It may have done its work.
    UnknownOutcome,
}

impl ErrorKind {
    pub fn words(self) -> &'static str {
        match self {
            ErrorKind::Failed => "failed",
            ErrorKind::Deadline => "stopped at its deadline",
            ErrorKind::Refused => "refused",
            ErrorKind::UnknownOutcome => "outcome unknown",
        }
    }
}

/// One step the guest waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scheduled {
    /// The label, with a counter when the label repeats. Stable across replays.
    pub key: String,
    pub label: String,
    /// The steps whose results the guest had read when it asked for this one.
    #[serde(default)]
    pub after: Vec<String>,
    pub step: Step,
}

/// What one call of the guest answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunOutput {
    /// Every step asked for that has no outcome in the history, the running ones included.
    Pending {
        steps: Vec<Scheduled>,
    },
    Done {
        result: Value,
    },
    Failed {
        why: String,
    },
    /// The replay asked for something else than the history answers.
    Diverged {
        why: String,
    },
}
