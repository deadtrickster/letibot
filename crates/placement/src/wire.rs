//! The box socket's wire: one JSON object per line each way. Fields are only ever added, so a
//! bridge and a service of different builds still read each other.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ladder::{Seat, Sticky};

/// One call. `requester` is filled by the bridge from its own seat, never by a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "verb")]
pub enum Call {
    #[serde(rename = "placement.start")]
    Start {
        worktree: String,
        needs: Value,
        #[serde(default)]
        mode: String,
        requester: String,
        #[serde(default)]
        seat: Seat,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sticky: Option<Sticky>,
    },
    /// The start ran: bind the hold to its session, released when the session closes.
    #[serde(rename = "placement.started")]
    Started { hold: String, session: String },
    /// Block until a queued hold is placed, refused or `timeout_ms` passes.
    #[serde(rename = "placement.wait")]
    Wait { hold: String, timeout_ms: u64 },
    #[serde(rename = "placement.status")]
    Status,
    #[serde(rename = "placement.cancel")]
    Cancel { hold: String },
    #[serde(rename = "placement.closed")]
    Closed { session: String },
    /// Re-place a running session on new needs. Answered like a start; the move is the
    /// requester's to run, and binding the new hold to the session releases the old one.
    #[serde(rename = "placement.move")]
    Move {
        session: String,
        needs: Value,
        requester: String,
    },
    /// Turn qwen4 back on for a need class it was turned off for.
    #[serde(rename = "placement.rearm")]
    Rearm { need: String },
}

/// The one answer shape. `outcome` is `placed`, `queued`, `refused`, `pinned`, `gone` or `ok`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Answer {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub door: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// `None` is this box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cargo_jobs: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    /// The one line the requester reads.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub line: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Value>,
}

impl Answer {
    pub fn refused(why: impl Into<String>) -> Answer {
        let why = why.into();
        Answer {
            ok: false,
            outcome: "refused".into(),
            line: format!("refused: {why}"),
            why,
            ..Answer::default()
        }
    }
}

/// One call on the socket at `path`. An error is the service being away, which the caller
/// treats as today's start with one warning.
pub fn call(path: &Path, c: &Call, timeout: Duration) -> std::io::Result<Answer> {
    let mut s = UnixStream::connect(path)?;
    s.set_read_timeout(Some(timeout))?;
    s.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut line = serde_json::to_string(c).map_err(std::io::Error::other)?;
    line.push('\n');
    s.write_all(line.as_bytes())?;
    let mut back = String::new();
    BufReader::new(s).read_line(&mut back)?;
    if back.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "the placement service closed without answering",
        ));
    }
    serde_json::from_str(back.trim()).map_err(std::io::Error::other)
}
