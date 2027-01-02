//! Carrying a conversation out of this head and into Codex: a rollout JSONL `codex resume <uuid>`
//! opens under `<CODEX_HOME>/sessions/YYYY/MM/DD/`, plus a Markdown copy a person can read.

use std::fmt;
use std::path::{Path, PathBuf};

use letibot_transcript::TranscriptItem;

use crate::{ImportError, Result};

/// What every rollout a handover writes carries, and where it came from.
#[derive(Debug, Clone)]
pub struct Meta {
    /// A fresh uuid for a handover: `codex resume <uuid>` finds the file by it.
    pub session_id: String,
    pub cwd: String,
    pub git_branch: Option<String>,
    /// `letibot-<version>`: the writer, never claimed to be a Codex release.
    pub version: String,
}

impl Meta {
    /// A handover's metadata: a fresh id, and the directory the conversation happened in.
    pub fn fresh(cwd: &Path, git_branch: Option<String>) -> Meta {
        Meta {
            session_id: letibot_claude::handover::new_session_id(),
            cwd: cwd.to_string_lossy().to_string(),
            git_branch,
            version: format!("letibot-{}", env!("CARGO_PKG_VERSION")),
        }
    }
}

/// What a handover wrote, and what it could not.
#[derive(Debug, Clone)]
pub struct Written {
    pub rollout: PathBuf,
    pub markdown: PathBuf,
    pub session_id: String,
    pub lines: u64,
    pub skipped: Skipped,
}

/// The rows that are not in the handover, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skipped {
    /// The session's own system prompt: Codex composes its own instructions.
    pub system: u64,
    /// Rows with nothing to say.
    pub marks: u64,
    /// Rows with no words in them (an assistant row with no text and no call).
    pub empty: u64,
    /// Rows whose time the source never recorded: their line carries the rollout's own time,
    /// because Codex's reader skips a line with no timestamp.
    pub no_time: u64,
}

impl Skipped {
    pub fn total(&self) -> u64 {
        self.system + self.marks + self.empty
    }

    /// The sentence the finish line carries.
    pub fn said(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.system > 0 {
            parts.push(format!(
                "{} system row(s) are not in it — Codex composes its own instructions",
                self.system
            ));
        }
        if self.marks > 0 {
            parts.push(format!(
                "{} marker row(s) are not in it — a compaction marker is structure, not words",
                self.marks
            ));
        }
        if self.empty > 0 {
            parts.push(format!("{} row(s) had nothing to say", self.empty));
        }
        if self.no_time > 0 {
            parts.push(format!(
                "{} line(s) carry the handover's own time instead of the row's, because the row \
                 had no recorded time and codex reads only lines with a timestamp",
                self.no_time
            ));
        }
        if parts.is_empty() {
            return "every row was carried".to_string();
        }
        format!("what is NOT in it: {}", parts.join("; "))
    }
}

impl fmt::Display for Skipped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.said())
    }
}

/// Write a whole conversation as a rollout `codex resume <uuid>` opens in `codex_home`, plus a
/// Markdown copy a person can read. `items` is `(ts_ms, item)` in conversation order, `0` meaning
/// no recorded time.
pub fn write_handover(
    items: &[(u64, TranscriptItem)],
    meta: &Meta,
    codex_home: &Path,
) -> Result<Written> {
    let _ = (items, meta);
    Err(ImportError::Io {
        path: codex_home.to_path_buf(),
        err: "the Codex handover is not built yet".to_string(),
    })
}

#[cfg(test)]
mod tests;
