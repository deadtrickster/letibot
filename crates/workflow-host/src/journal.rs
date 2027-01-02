//! One run's journal: `journal.ndjson`, a record per line, synced before the act it announces. The
//! run's lock makes this process its only writer.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use letibot_workflow::{Outcome, Scheduled};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Proc, now_ms};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub seq: u64,
    pub at_ms: u64,
    pub entry: Entry,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Entry {
    Started(Started),
    /// The guest asked for a step.
    Scheduled(Scheduled),
    /// The step is about to be handed to a runner. Written first, so a step that may have run is
    /// never taken for one that did not.
    Dispatched {
        key: String,
        attempt: u32,
    },
    Outcome {
        key: String,
        outcome: Outcome,
    },
    /// Another process took the run up.
    Resumed {
        driver: Proc,
    },
    /// The driver stopped without an end: a person has to look.
    Parked {
        why: String,
    },
    Ended(Ended),
}

/// What a run is, fixed for its life.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Started {
    pub run: String,
    pub workflow: String,
    pub module_sha256: String,
    pub manifest_sha256: String,
    pub args: Vec<String>,
    /// The folder it was started in, where a command runs unless it names another.
    pub folder: String,
    pub driver: Proc,
    /// Who asked for it, taken while the process that started it was still here to say. A pid on
    /// its own is no answer once the run is old: this is the part of the trigger that outlives it.
    #[serde(default)]
    pub trigger: Trigger,
}

/// How a run came to be, as its own driver process knew it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trigger {
    /// The driver's own command line, as it was typed.
    #[serde(default)]
    pub command: String,
    /// The session whose shell started it, from the mark that shell carries (`LETIBOT_SESSION`).
    /// Empty when nothing started it but a person at a terminal.
    #[serde(default)]
    pub session: String,
}

impl Trigger {
    /// What this process was started with. Read here, at the run's first record, because it is the
    /// only moment both are certain: the command line is this process's own and the mark is the
    /// environment it was handed.
    pub fn me() -> Trigger {
        Trigger {
            command: std::env::args().collect::<Vec<_>>().join(" "),
            session: std::env::var(letibot_tools::remote::SESSION_MARK).unwrap_or_default(),
        }
    }

    /// What started it, in one word: a session's shell, a terminal, or something this record cannot
    /// say — which is every run journaled before the trigger was kept.
    pub fn kind(&self) -> &'static str {
        if !self.session.is_empty() {
            "session"
        } else if !self.command.is_empty() {
            "cli"
        } else {
            "unknown"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Ended {
    Done { result: Value },
    Failed { why: String },
}

pub struct Journal {
    file: File,
    path: PathBuf,
    next: u64,
}

impl Journal {
    pub fn create(path: &Path) -> Result<Journal, String> {
        let file = File::options()
            .append(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Journal {
            file,
            path: path.to_path_buf(),
            next: 0,
        })
    }

    /// Open to go on writing. A last line with no end is a write that a crash cut short; nothing
    /// was done on its word, so it is cut off.
    pub fn open(path: &Path) -> Result<(Journal, Vec<Record>), String> {
        let said = |e: std::io::Error| format!("{}: {e}", path.display());
        let mut file = File::options()
            .read(true)
            .append(true)
            .open(path)
            .map_err(said)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(said)?;
        let whole = whole_lines(&bytes);
        let records = parse(path, whole)?;
        if whole.len() < bytes.len() {
            file.set_len(whole.len() as u64).map_err(said)?;
            file.seek(SeekFrom::End(0)).map_err(said)?;
            file.sync_all().map_err(said)?;
        }
        let next = records.len() as u64;
        Ok((
            Journal {
                file,
                path: path.to_path_buf(),
                next,
            },
            records,
        ))
    }

    /// Read without the lock, for a listing: a line being written now is left out.
    pub fn read(path: &Path) -> Result<Vec<Record>, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        parse(path, whole_lines(&bytes))
    }

    /// Append one record; it is on disk when this returns.
    pub fn append(&mut self, entry: Entry) -> Result<Record, String> {
        let record = Record {
            seq: self.next,
            at_ms: now_ms(),
            entry,
        };
        let said = |e: std::io::Error| format!("{}: {e}", self.path.display());
        let mut line = serde_json::to_vec(&record).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.file.write_all(&line).map_err(said)?;
        self.file.sync_data().map_err(said)?;
        self.next += 1;
        Ok(record)
    }
}

fn whole_lines(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    &bytes[..end]
}

fn parse(path: &Path, bytes: &[u8]) -> Result<Vec<Record>, String> {
    let mut out: Vec<Record> = Vec::new();
    for (i, line) in bytes.split(|b| *b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let at = |why: String| format!("{} line {}: {why}", path.display(), i + 1);
        let record: Record = serde_json::from_slice(line).map_err(|e| at(e.to_string()))?;
        if record.seq != out.len() as u64 {
            return Err(at(format!(
                "record {} where {} belongs",
                record.seq,
                out.len()
            )));
        }
        out.push(record);
    }
    Ok(out)
}
