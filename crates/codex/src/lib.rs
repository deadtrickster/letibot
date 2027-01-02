//! Reading, and writing, a Codex rollout — the JSONL transcript `$CODEX_HOME/sessions` keeps.
//! The read is read-only and turns Codex's `response_item` lines into this head's rows; the
//! writer in [`handover`] makes the return trip a rollout `codex resume <uuid>` opens.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use letibot_transcript::TranscriptItem;

/// The return trip: writing a rollout `codex resume <uuid>` opens, plus a Markdown copy.
pub mod handover;

/// Everything that can stop a read.
#[derive(Debug)]
pub enum ImportError {
    /// The Codex home is not there, or is not a directory. Reported as *this* and not as
    /// "no such session", because the two are different facts.
    NoDirectory { path: PathBuf, err: String },
    /// The home is there and no rollout has that id.
    NoSuchSession { id: String, dir: PathBuf },
    /// A file that the listing named could not be opened or read.
    Io { path: PathBuf, err: String },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::NoDirectory { path, err } => write!(
                f,
                "no Codex sessions directory at {} ({err}). There is nothing to import from — \
                 this is the directory being absent or unreadable, not the rollout being absent.",
                path.display()
            ),
            ImportError::NoSuchSession { id, dir } => write!(
                f,
                "Codex has no rollout `{id}` under {}. The id is the session's own uuid, and \
                 `--list-codex` prints them with the `cx-` mark this head strips.",
                dir.display()
            ),
            ImportError::Io { path, err } => write!(f, "reading {}: {err}", path.display()),
        }
    }
}

impl std::error::Error for ImportError {}

pub type Result<T> = std::result::Result<T, ImportError>;

/// Token counts, in Codex's own units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        [
            self.output,
            self.reasoning,
            self.cache_read,
            self.cache_write,
        ]
        .into_iter()
        .fold(self.input, u64::saturating_add)
    }
}

/// One rollout's own metadata - whose conversation it is, what a picker row shows, and the
/// progress denominator.
#[derive(Debug, Clone, Default)]
pub struct SessionMeta {
    /// The uuid the rollout's file name ends in - the id this head prefixes with `cx-`.
    pub id: String,
    pub path: PathBuf,
    /// The `cwd` the conversation ran in.
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    /// `turn_context.model` - Codex's own model id, not one of this box's aliases.
    pub model: Option<String>,
    /// Codex's own `cli_version` from `session_meta`.
    pub version: Option<String>,
    pub provider: Option<String>,
    /// The first thing the operator said - the line a picker row shows.
    pub first: String,
    pub bytes: u64,
    /// The file's own mtime, in ms since the epoch. Taken from the filesystem, never from a
    /// clock read at import time.
    pub mtime_ms: u64,
}

impl SessionMeta {
    /// What every imported row is, and whose it was, so a reader who cannot tell whose sentence
    /// it is can weigh it.
    pub fn origin(&self) -> String {
        let _ = self;
        String::new()
    }

    /// The picker/CLI line: the id a person types, then when, how big, whose model, and the
    /// first thing that was said.
    pub fn line(&self) -> String {
        let _ = self;
        String::new()
    }

    /// The plain data form, for `--tsv`: id, mtime, bytes, model, cwd, first line.
    pub fn tsv(&self) -> String {
        let _ = self;
        String::new()
    }
}

/// A whole rollout, as far as the header needs it before the first row.
#[derive(Debug, Clone)]
pub struct Tree {
    pub root: SessionMeta,
}

/// One row to append: a transcript item, the rollout it came from, and the moment it happened.
/// `ts_ms` is the line's own `timestamp`, taken and never invented.
#[derive(Debug, Clone)]
pub struct Row {
    pub source_session: String,
    pub line: u64,
    pub uuid: String,
    pub ts_ms: u64,
    pub item: TranscriptItem,
}

/// A line that is real but is not a transcript row - an unknown type, a harness message, an
/// unpaired block. Counted and said, never dropped.
#[derive(Debug, Clone)]
pub struct Scrap {
    pub source_session: String,
    pub line: u64,
    pub uuid: String,
    pub ts_ms: u64,
    pub tag: String,
    pub said: String,
}

/// What [`Source::read`] hands its sink, in order.
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum Event {
    /// Bytes of the file consumed against its size, which is known before the first row.
    Progress {
        bytes: u64,
        total: u64,
    },
    Row(Row),
    Scrap(Scrap),
}

/// What a whole read produced - the numbers the finish line and `/status` keep.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// The file's size (the denominator).
    pub bytes: u64,
    /// Lines in the file, blank ones included.
    pub lines: u64,
    /// Transcript rows emitted.
    pub rows: u64,
    /// Lines that became a sentence rather than a row.
    pub scraps: u64,
    /// Every line type seen, as seen.
    pub by_type: BTreeMap<String, u64>,
    /// Line types this build does not read, counted individually.
    pub unknown_types: BTreeMap<String, u64>,
    /// Lines whose JSON would not parse.
    pub malformed: u64,
    /// Reasoning rows carried as reasoning.
    pub reasoning: u64,
    /// Tool results whose call this build never saw.
    pub unpaired_results: u64,
    /// Harness-injected messages (instructions, environment, skills) that are not rows.
    pub injected: u64,
    /// Codex's own token count for the conversation, in its own units.
    pub tokens: Tokens,
}

impl Report {
    /// The sentence the finish line and `/status` carry.
    pub fn summary(&self) -> String {
        let _ = self;
        String::new()
    }
}

/// A read-only handle on a Codex home (`$CODEX_HOME`, holding `sessions/` and
/// `archived_sessions/`).
pub struct Source {
    dir: PathBuf,
}

impl Source {
    /// Open the home, and prove it is one now rather than on the first read: a path that is a
    /// file, or is gone, is [`ImportError::NoDirectory`] here.
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::read_dir(dir).map_err(|e| ImportError::NoDirectory {
            path: dir.to_path_buf(),
            err: e.to_string(),
        })?;
        Ok(Source {
            dir: dir.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Every rollout, newest first.
    pub fn sessions(&self) -> Result<Vec<SessionMeta>> {
        Ok(Vec::new())
    }

    /// The whole rollout `id` names: its metadata.
    pub fn tree(&self, id: &str) -> Result<Tree> {
        Err(ImportError::NoSuchSession {
            id: id.to_string(),
            dir: self.dir.clone(),
        })
    }

    /// Just the session's `cwd`, so the imported session's tools are confined to the tree the
    /// conversation was had in.
    pub fn directory(&self, id: &str) -> Result<String> {
        Ok(self.tree(id)?.root.cwd.unwrap_or_default())
    }

    /// Read the rollout, line by line, in the order it was written.
    pub fn read(&self, id: &str, sink: &mut dyn FnMut(Event)) -> Result<Report> {
        let _ = (id, sink);
        Ok(Report::default())
    }

    /// The rollout file `id` names, for a reader that pages it by byte ranges itself.
    pub fn locate(&self, id: &str) -> Result<PathBuf> {
        Err(ImportError::NoSuchSession {
            id: id.to_string(),
            dir: self.dir.clone(),
        })
    }
}

/// Whether `id` can be a rollout's uuid: bare hex digits and dashes, bounded.
pub fn is_session_id(id: &str) -> bool {
    letibot_claude::is_session_id(id)
}

/// The per-line interpreter [`Source::read`] runs, for a caller that feeds lines itself.
#[derive(Default)]
pub struct LineReader {
    report: Report,
}

impl LineReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// One complete line.
    pub fn line(&mut self, sid: &str, line_no: u64, raw: &str, sink: &mut dyn FnMut(Event)) {
        let _ = (sid, line_no, raw, sink);
    }

    pub fn report(&self) -> &Report {
        &self.report
    }
}

/// The prefix of a letibot session that reads a Codex rollout in without moving onto the engine.
pub const IMPORT_PREFIX: &str = "cx-";

/// The prefix of a letibot session that continues a Codex conversation on the Codex engine.
pub const CONTINUE_PREFIX: &str = "codex-";

/// The idempotency rule, in one place: a `cx-` or `codex-` session names a rollout to read in,
/// and only when the session is NOT already a resume.
pub fn import_target(resumed: bool, session_id: &str) -> Option<&str> {
    if resumed {
        return None;
    }
    session_id
        .strip_prefix(IMPORT_PREFIX)
        .or_else(|| continued(session_id))
        .filter(|id| !id.is_empty())
}

/// The Codex id a `codex-<id>` session continues.
pub fn continued(session_id: &str) -> Option<&str> {
    session_id
        .strip_prefix(CONTINUE_PREFIX)
        .filter(|id| is_session_id(id))
}

/// Where Codex's home is, if it is anywhere: `$CODEX_HOME` wins, otherwise `~/.codex`.
pub fn default_codex_home() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CODEX_HOME") {
        return Some(PathBuf::from(p));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".codex"))
}

#[cfg(test)]
mod tests;
