//! What an open or a turn refuses with, and the one question a caller asks of it: whether the
//! refusal came from the provider rather than from this process.

use super::*;

#[derive(Debug)]
pub enum HarnessError {
    Setup(String),
    Turn(TurnFailure),
    Store(String),
    /// The model went round the tool loop `max_tool_rounds` times and was still producing results:
    /// the backstop, not a judgement about the work, and reported rather than silently truncated to
    /// whatever the last round happened to say.
    LoopBound {
        rounds: usize,
    },
    /// The turn stopped because the next round would not fit the window: not a failure of the work,
    /// since `Sessions` compacts before the next turn. `resident` and `window` are in `unit`, and
    /// `ledger` keeps the box's own pair for the parenthesis.
    ContextWall {
        rounds: usize,
        resident: u64,
        window: u64,
        unit: String,
        ledger: (u64, u64),
        /// What `git status --porcelain` said about the workspace at the moment of the wall. The
        /// sentence about committed work is git's answer and not this daemon's claim: a wall
        /// reached with 28 files uncommitted was reported as *everything produced is committed*,
        /// and that is the one thing an operator must be able to trust.
        work: Worktree,
    },
    /// The progress check fired: `stall_rounds` consecutive rounds produced nothing this turn had not
    /// already seen. `evidence` names what the detector saw, because a stop that cites evidence is one
    /// an operator can contradict and a round count is not.
    NoProgress {
        evidence: String,
    },
    /// The endpoint failed, and this is the whole account of it: the class, how many times the call
    /// was tried and for how long, and the provider's own last words. `cause` stays typed because two
    /// questions are asked of a failure after it is said, and nothing about it is secret.
    Endpoint {
        said: String,
        cause: letibot_turn::HttpError,
    },
    /// The provider put a time on a usage limit, so the session is parked until it and the same
    /// turn is owed again there. Not a failure of the work: `said` is the whole account, and the
    /// turn's ending is published as the park rather than as a failure.
    LimitParked {
        said: String,
    },
    /// A round waiting for a seat on a full model server never went out - a person stopped
    /// the turn, or the session closed under it. Not fatal: the next turn asks the server again,
    /// and the seat may well be free by then. `said` is the whole account, with the numbers.
    SeatWait {
        said: String,
    },
    /// The daemon this turn runs in is leaving - its bounded scope is at its age - and the turn
    /// ended at its own round boundary rather than under the scope's wall-clock bound mid-round.
    /// Not a failure of the work: the session comes back in a fresh scope and the rows this turn
    /// wrote are already in the store. `said` names the bound.
    DaemonRestart {
        said: String,
    },
}

impl HarnessError {
    /// The HTTP failure underneath this error, for the two questions asked after it is
    /// said - never for re-deciding whether to retry, which the ladder already answered.
    pub fn http_cause(&self) -> Option<&letibot_turn::HttpError> {
        match self {
            HarnessError::Turn(TurnFailure::Http(e)) | HarnessError::Endpoint { cause: e, .. } => {
                Some(e)
            }
            _ => None,
        }
    }
}

impl std::fmt::Display for HarnessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HarnessError::Setup(s) => write!(f, "{s}"),
            HarnessError::Turn(e) => write!(f, "{e}"),
            // The whole account of one endpoint failure: what it was, how many calls it
            // took, and what the provider said last. See [`HarnessError::Endpoint`].
            HarnessError::Endpoint { said, .. } => {
                if said.contains("/retry asks again") {
                    write!(f, "{said}")
                } else {
                    write!(f, "{said} · /retry asks again")
                }
            }
            HarnessError::Store(s) => write!(f, "store: {s}"),
            // Never "the model called tools N times without answering": it WAS answering and had not
            // finished, and reaching here means every round still produced new results, which is a fact
            // about the size of the task and not about the model.
            HarnessError::ContextWall {
                rounds,
                resident,
                window,
                unit,
                ledger,
                work,
            } => write!(
                f,
                "stopped after {rounds} round(s) at the context wall: {resident} of \
                 {window} {unit} resident{} and the next round would not fit. {} A compaction \
                 was ATTEMPTED — whether it succeeded is its own line above, because a summary \
                 turn can refuse (it may not call tools) and saying it worked when it did not is \
                 the failure this whole check exists to avoid. If it compacted, the turn continues \
                 on the summary by itself, a bounded number of times; if the wall comes back after \
                 those, the task does not fit the window and `/compact` or a fresh session is the \
                 way past it.",
                if *ledger == (*resident, *window) {
                    String::new()
                } else {
                    format!(" ({} of {} ledger tokens)", ledger.0, ledger.1)
                },
                work.said()
            ),
            HarnessError::LoopBound { rounds } => write!(
                f,
                "stopped after {rounds} rounds — the round backstop, and it is not a \
                 judgement about the work: the turn was still producing results it had \
                 not seen before when the bound was reached. The progress check did not \
                 fire. Raise --max-tool-rounds if the task is this big."
            ),
            HarnessError::NoProgress { evidence } => write!(f, "{evidence}"),
            HarnessError::LimitParked { said } => write!(f, "{said}"),
            HarnessError::SeatWait { said } => write!(f, "{said}"),
            HarnessError::DaemonRestart { said } => write!(f, "{said}"),
        }
    }
}

impl std::error::Error for HarnessError {}

/// What the workspace's own git says about the work the turn produced, read at the wall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Worktree {
    /// `git status --porcelain` printed nothing.
    Clean,
    /// It printed `n` entries: the files the branch does not hold.
    Dirty { n: usize, path: String },
    /// git would not answer - no repository, or a git that failed - so nothing is claimed either
    /// way. The sentence says what it could not read, because *might be fine* is not a status.
    Unknown(String),
}

impl Worktree {
    /// The workspace's own answer, read through the same `git status --porcelain` the deliverable
    /// check reads, so a child's nudge and a wall cannot disagree about whether a tree is dirty.
    pub fn of(workspace: &std::path::Path) -> Worktree {
        let path = workspace.display().to_string();
        match crate::mergequeue::git::uncommitted_work(workspace) {
            Ok(files) if files.is_empty() => Worktree::Clean,
            Ok(files) => Worktree::Dirty {
                n: files.len(),
                path,
            },
            // `uncommitted_work` answers `Err` with git's own words: "not a git repository", or
            // the failure. Either way the daemon could not read it, and says so.
            Err(why) => Worktree::Unknown(why),
        }
    }

    /// The sentence the wall carries: git's answer in the reader's words, and never the claim of
    /// one when git said the other.
    pub fn said(&self) -> String {
        match self {
            Worktree::Clean => {
                "`git status --porcelain` in the workspace is clean, so everything this turn \
                 produced is committed."
                    .into()
            }
            Worktree::Dirty { n, path } => format!(
                "{n} file(s) are NOT committed: `git status --porcelain` in {path} lists them, and \
                 the branch does not hold them."
            ),
            Worktree::Unknown(why) => format!(
                "It cannot tell what this turn produced that is committed: `git status \
                 --porcelain` would not answer for the workspace ({why})."
            ),
        }
    }
}

/// What a child tells its parent about a turn that failed: the wall's own `Display` is a page of
/// token numbers the parent cannot act on, and the move it CAN make is to resume the child.
pub(crate) fn said_failure(e: &HarnessError) -> String {
    match e {
        HarnessError::ContextWall { .. } => "ran out of room; resume it with task_message".into(),
        // The daemon it ran in is going; the work is not wrong. A parent that hears this re-asks
        // the child once its session is back, which is what `task_message` is for.
        HarnessError::DaemonRestart { .. } => {
            "its daemon restarted for its scope's age; resume it with task_message".into()
        }
        other => other.to_string(),
    }
}

impl From<TurnFailure> for HarnessError {
    fn from(e: TurnFailure) -> Self {
        HarnessError::Turn(e)
    }
}

impl From<letibot_turn::EngineError> for HarnessError {
    fn from(e: letibot_turn::EngineError) -> Self {
        HarnessError::Turn(TurnFailure::Engine(e))
    }
}
