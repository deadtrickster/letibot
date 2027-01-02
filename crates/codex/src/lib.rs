//! Reading, and writing, a Codex rollout — the JSONL transcript `$CODEX_HOME/sessions` keeps.
//! The read is read-only and turns Codex's `response_item` lines into this head's rows; the
//! writer in [`handover`] makes the return trip a rollout `codex resume <uuid>` opens.
//! The shapes are codex-cli 0.180.0's own, verified against the pinned CLI's rollout file:
//! `session_meta`, `turn_context`, `response_item` (message/reasoning/function_call/
//! function_call_output), `event_msg` and `token_usage_record`. Unknown types become a counted
//! [`Scrap`], never a guess.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use letibot_claude::{bytes_human, first_line_of, parse_ts};
use letibot_transcript::{
    ReasoningField, Speaker, ToolCall, ToolOutcome, TranscriptItem, UserPart,
};
use serde_json::Value;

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
        let model = self.model.as_deref().unwrap_or("another model");
        let mut s = format!(
            "imported from Codex — `{}` in {}",
            self.id,
            self.cwd
                .as_deref()
                .unwrap_or("a directory it did not record")
        );
        if let Some(b) = self.git_branch.as_deref().filter(|b| !b.is_empty()) {
            s.push_str(&format!(" (branch {b})"));
        }
        s.push_str(&format!(", run under {model}"));
        if let Some(v) = self.version.as_deref().filter(|v| !v.is_empty()) {
            s.push_str(&format!(" (codex {v})"));
        }
        s
    }

    /// The picker/CLI line: the id a person types, then when, how big, whose model, and the
    /// first thing that was said.
    pub fn line(&self) -> String {
        let when = if self.mtime_ms == 0 {
            "never".to_string()
        } else {
            let iso = letibot_claude::handover::iso_ts(self.mtime_ms);
            format!("{} {}Z", &iso[..10], &iso[11..16])
        };
        format!(
            "cx-{}  {when}  {:>10}  {:<20}  {}",
            self.id,
            bytes_human(self.bytes),
            self.model.as_deref().unwrap_or("-"),
            if self.first.is_empty() {
                "(no operator line)"
            } else {
                &self.first
            }
        )
    }

    /// The plain data form, for `--tsv`: id, mtime, bytes, model, cwd, first line.
    pub fn tsv(&self) -> String {
        let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
        format!(
            "cx-{}\t{}\t{}\t{}\t{}\t{}",
            self.id,
            self.mtime_ms,
            self.bytes,
            clean(self.model.as_deref().unwrap_or("")),
            clean(self.cwd.as_deref().unwrap_or("")),
            clean(&self.first)
        )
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
        let mut s = format!(
            "imported {} row(s) from a Codex rollout of {} line(s) and {}",
            self.rows,
            self.lines,
            bytes_human(self.bytes)
        );
        if self.tokens.total() > 0 {
            s.push_str(&format!(
                "; codex recorded {} token(s) on it, in its own units — history, not this \
                 session's budget",
                self.tokens.total()
            ));
        }
        if self.reasoning > 0 {
            s.push_str(&format!(
                "; {} reasoning row(s) carried as reasoning",
                self.reasoning
            ));
        }
        if self.injected > 0 {
            s.push_str(&format!(
                "; {} harness-injected message(s) (instructions, environment, skills) are \
                 Codex's own context and not rows",
                self.injected
            ));
        }
        if self.unpaired_results > 0 {
            s.push_str(&format!(
                "; {} tool result(s) answer a call this build never saw and are named `tool`",
                self.unpaired_results
            ));
        }
        if self.malformed > 0 {
            s.push_str(&format!(
                "; {} line(s) would not parse and were said, not dropped",
                self.malformed
            ));
        }
        if !self.unknown_types.is_empty() {
            let named: Vec<String> = self
                .unknown_types
                .iter()
                .map(|(t, n)| format!("`{t}` × {n}"))
                .collect();
            s.push_str(&format!(
                "; {} line type(s) this build does not read were counted and said, not \
                 dropped: {}",
                self.unknown_types.len(),
                named.join(", ")
            ));
        }
        s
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

    /// The rollout files this home holds: `sessions/**/rollout-*.jsonl` and
    /// `archived_sessions/**/rollout-*.jsonl`. A directory handed in that has neither is read
    /// as the tree itself, so a bare sessions directory works too.
    fn rollout_paths(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = ["sessions", "archived_sessions"]
            .iter()
            .map(|s| self.dir.join(s))
            .filter(|p| p.is_dir())
            .collect();
        if roots.is_empty() {
            roots.push(self.dir.clone());
        }
        let mut out = Vec::new();
        for root in &roots {
            collect_rollouts(root, &mut out);
        }
        out.sort();
        out
    }

    /// Every rollout, newest first.
    pub fn sessions(&self) -> Result<Vec<SessionMeta>> {
        let mut out = Vec::new();
        for path in self.rollout_paths() {
            let Some(id) = rollout_id_of(&path) else {
                continue;
            };
            if let Ok(meta) = self.meta(&id, &path) {
                out.push(meta);
            }
        }
        out.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    /// The whole rollout `id` names: its metadata.
    pub fn tree(&self, id: &str) -> Result<Tree> {
        let path = self.find(id)?;
        let root = self.meta(id, &path)?;
        Ok(Tree { root })
    }

    /// Just the session's `cwd`, so the imported session's tools are confined to the tree the
    /// conversation was had in. Empty when the rollout recorded none.
    pub fn directory(&self, id: &str) -> Result<String> {
        Ok(self.tree(id)?.root.cwd.unwrap_or_default())
    }

    /// Read the rollout, line by line, in the order it was written.
    pub fn read(&self, id: &str, sink: &mut dyn FnMut(Event)) -> Result<Report> {
        let path = self.find(id)?;
        let tree = self.tree(id)?;
        let total = tree.root.bytes;
        let file = std::fs::File::open(&path).map_err(|e| ImportError::Io {
            path: path.clone(),
            err: e.to_string(),
        })?;
        let mut reader = BufReader::with_capacity(1 << 16, file);

        let mut report = Report {
            bytes: total,
            ..Default::default()
        };
        let mut st = State::default();
        let mut buf = String::new();
        let mut line_no = 0u64;
        let mut done = 0u64;
        loop {
            buf.clear();
            let got = reader.read_line(&mut buf).map_err(|e| ImportError::Io {
                path: path.clone(),
                err: e.to_string(),
            })?;
            if got == 0 {
                break;
            }
            line_no += 1;
            // Clamped: the last line of a file may have no trailing newline.
            done = (done + got as u64).min(total);
            sink(Event::Progress { bytes: done, total });
            interpret(
                id,
                line_no,
                buf.trim_end(),
                buf.ends_with('\n'),
                &mut st,
                &mut report,
                sink,
            );
        }
        report.lines = line_no;
        Ok(report)
    }

    /// The rollout file `id` names, for a reader that pages it by byte ranges itself.
    pub fn locate(&self, id: &str) -> Result<PathBuf> {
        self.find(id)
    }

    fn find(&self, id: &str) -> Result<PathBuf> {
        let not_found = || ImportError::NoSuchSession {
            id: id.to_string(),
            dir: self.dir.clone(),
        };
        // The id becomes a file name's suffix, so a `/` or `..` would name a file outside the home.
        if !is_session_id(id) {
            return Err(not_found());
        }
        let want = id.to_ascii_lowercase();
        for path in self.rollout_paths() {
            if rollout_id_of(&path).is_some_and(|i| i == want) {
                return Ok(path);
            }
        }
        Err(not_found())
    }

    fn meta(&self, id: &str, path: &Path) -> Result<SessionMeta> {
        let md = std::fs::metadata(path).map_err(|e| ImportError::Io {
            path: path.to_path_buf(),
            err: e.to_string(),
        })?;
        let mtime_ms = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let head = head_scan(path);
        Ok(SessionMeta {
            id: id.to_string(),
            path: path.to_path_buf(),
            cwd: head.cwd,
            git_branch: head.branch,
            model: head.model,
            version: head.version,
            provider: head.provider,
            first: head.first,
            bytes: md.len(),
            mtime_ms,
        })
    }
}

/// Append every `rollout-*.jsonl` under `dir`, at any depth the date directories take.
fn collect_rollouts(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_rollouts(&p, out);
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
        {
            out.push(p);
        }
    }
}

/// The uuid a rollout's file name ends in: `rollout-<date>-<uuid>.jsonl`. `None` for a file
/// whose stem does not carry a 36-character uuid.
fn rollout_id_of(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let tail = stem.get(stem.len().checked_sub(36)?..)?;
    let b = tail.as_bytes();
    let dashes = [8usize, 13, 18, 23];
    let uuid = b.len() == 36
        && b.iter().enumerate().all(|(i, c)| {
            if dashes.contains(&i) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        });
    uuid.then(|| tail.to_ascii_lowercase())
}

/// Whether `id` can be a rollout's uuid: bare hex digits and dashes, bounded.
pub fn is_session_id(id: &str) -> bool {
    letibot_claude::is_session_id(id)
}

/// The per-line interpreter [`Source::read`] runs, for a caller that feeds lines itself: a page
/// read backwards from a byte offset, or a tail of a file that is still growing. The state (the
/// calls it has seen, the kinds it has already said) carries across [`LineReader::line`] calls.
#[derive(Default)]
pub struct LineReader {
    st: State,
    report: Report,
}

impl LineReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// One complete line. `line_no` is echoed on what it emits and is whatever the caller pages by.
    pub fn line(&mut self, sid: &str, line_no: u64, raw: &str, sink: &mut dyn FnMut(Event)) {
        interpret(
            sid,
            line_no,
            raw.trim_end(),
            true,
            &mut self.st,
            &mut self.report,
            sink,
        );
    }

    pub fn report(&self) -> &Report {
        &self.report
    }
}

/// The reader's own state across lines: the calls it has seen (so a result can carry its name)
/// and which kinds of line it has already said.
#[derive(Default)]
struct State {
    tools: HashMap<String, String>,
    said: BTreeSet<String>,
}

/// What the head of a rollout says - read without walking the whole file.
#[derive(Default)]
struct Head {
    first: String,
    model: Option<String>,
    cwd: Option<String>,
    branch: Option<String>,
    version: Option<String>,
    provider: Option<String>,
}

/// How much of a rollout the listing reads: the first operator line is never past the first
/// page of a real session, and the cap keeps a huge rollout answering in milliseconds.
const HEAD_LINES: u64 = 400;

fn head_scan(path: &Path) -> Head {
    let mut head = Head::default();
    let Ok(file) = std::fs::File::open(path) else {
        return head;
    };
    let mut reader = BufReader::with_capacity(1 << 16, file);
    let mut buf = String::new();
    let mut n = 0u64;
    while n < HEAD_LINES {
        buf.clear();
        let Ok(got) = reader.read_line(&mut buf) else {
            break;
        };
        if got == 0 {
            break;
        }
        n += 1;
        let Ok(v) = serde_json::from_str::<Value>(buf.trim_end()) else {
            continue;
        };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = &v["payload"];
        match ty {
            "session_meta" => {
                if head.cwd.is_none() {
                    head.cwd = text_at(payload, "cwd");
                }
                if head.version.is_none() {
                    head.version = text_at(payload, "cli_version");
                }
                if head.provider.is_none() {
                    head.provider = text_at(payload, "model_provider");
                }
                if head.model.is_none() {
                    head.model = text_at(payload, "model");
                }
                if head.branch.is_none() {
                    head.branch = payload
                        .pointer("/git/branch")
                        .and_then(Value::as_str)
                        .or_else(|| payload.get("git_branch").and_then(Value::as_str))
                        .map(str::to_string);
                }
            }
            "turn_context" => {
                if head.cwd.is_none() {
                    head.cwd = text_at(payload, "cwd");
                }
                if head.model.is_none() {
                    head.model = text_at(payload, "model");
                }
            }
            "event_msg" => {
                if payload.get("type").and_then(Value::as_str) == Some("thread_settings_applied") {
                    if head.model.is_none() {
                        head.model = payload
                            .pointer("/thread_settings/model")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    if head.cwd.is_none() {
                        head.cwd = payload
                            .pointer("/thread_settings/cwd")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                }
            }
            "response_item" => {
                let asked = head.first.is_empty()
                    && payload.get("type").and_then(Value::as_str) == Some("message")
                    && payload.get("role").and_then(Value::as_str) == Some("user")
                    && !matches!(who_of(payload), Who::Injected(_));
                if asked {
                    for text in blocks_text(payload, &["input_text", "text", "output_text"]) {
                        if text.trim().is_empty() || harness_frame(&text).is_some() {
                            continue;
                        }
                        head.first = first_line_of(&text);
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    head
}

fn text_at(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Who a `message` item's words belong to, as the source itself declares it: the provenance
/// Codex records per content item. Absent is the operator's own line (the handover writes that
/// provenance explicitly, and older rollouts carry none).
enum Who {
    Operator,
    Agent,
    Peer(String),
    Injected(&'static str),
    None,
}

fn who_of(payload: &Value) -> Who {
    let meta = payload
        .pointer("/internal_chat_message_metadata_passthrough/content_item_metadata")
        .and_then(Value::as_array);
    if let Some(list) = meta {
        for m in list {
            let ty = m
                .pointer("/provenance/type")
                .and_then(Value::as_str)
                .unwrap_or("");
            match ty {
                "user" => return Who::Operator,
                "letibot_agent" => return Who::Agent,
                "peer" => {
                    let from = m
                        .pointer("/provenance/from")
                        .and_then(Value::as_str)
                        .unwrap_or("another agent");
                    return Who::Peer(from.to_string());
                }
                "harness" => return Who::Injected("harness"),
                "skills" => return Who::Injected("skills"),
                "hook" => return Who::Injected("hook"),
                _ => {}
            }
        }
    }
    if let Some(list) = payload
        .pointer("/internal_chat_message_metadata_passthrough/content_item_kinds")
        .and_then(Value::as_array)
    {
        let kinds: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
        if !kinds.is_empty() && !kinds.contains(&"user.text") {
            return Who::Injected("harness");
        }
    }
    Who::None
}

/// A frame Codex wraps its own context in - the environment, the instructions, the skills.
fn harness_frame(text: &str) -> Option<&'static str> {
    let t = text.trim_start();
    for (open, tag) in [
        ("<environment_context>", "environment_context"),
        ("<user_instructions>", "user_instructions"),
        ("<skills_instructions>", "skills_instructions"),
        ("<permissions instructions>", "permissions"),
        ("<permissions_instructions>", "permissions"),
    ] {
        if t.starts_with(open) {
            return Some(tag);
        }
    }
    None
}

/// Every block of one kind in a `message` item's content, in order.
fn blocks_text(payload: &Value, kinds: &[&str]) -> Vec<String> {
    payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|b| {
            b.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| kinds.contains(&t))
        })
        .filter_map(|b| b.get("text").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn refusals(payload: &Value) -> Vec<String> {
    payload
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("refusal"))
        .filter_map(|b| b.get("refusal").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// The text parts of a reasoning item's `content` (or `summary` when content is empty), one
/// string: what Codex replayed to its own model is the content.
fn joined_text(v: Option<&Value>) -> Option<String> {
    let parts: Vec<&str> = v
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|x| x.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
}

/// A tool output as one string: Codex writes a string, and older shapes an array of blocks.
fn flatten_output(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|it| match it {
                Value::String(s) => s.clone(),
                other => other
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| other.to_string()),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Codex's exec wrapper names the exit code on its own line: a non-zero code is a failed call.
fn outcome_of(output: &str) -> ToolOutcome {
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("Process exited with code ") {
            let digits: String = rest
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let Ok(code) = digits.parse::<i64>()
                && code != 0
            {
                return ToolOutcome::Failed {
                    reason: format!("exit code {code}"),
                };
            }
        }
    }
    ToolOutcome::Ok
}

/// The tool name and arguments this head keeps: Codex's own shell call is this head's `shell`,
/// with the command under `command` the way every other engine's shell call spells it. Any other
/// call keeps Codex's name and its raw arguments.
fn map_call(name: &str, arguments: &str) -> (String, String) {
    match name {
        "exec_command" | "shell" | "shell_command" | "local_shell" => {
            let command = serde_json::from_str::<Value>(arguments).ok().and_then(|v| {
                v.get("cmd")
                    .or_else(|| v.get("command"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
            match command {
                Some(cmd) => (
                    "shell".to_string(),
                    serde_json::json!({ "command": cmd }).to_string(),
                ),
                None => ("shell".to_string(), arguments.to_string()),
            }
        }
        other => (other.to_string(), arguments.to_string()),
    }
}

fn tokens_of(v: &Value) -> Tokens {
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Tokens {
        input: n("input_tokens"),
        output: n("output_tokens"),
        reasoning: n("reasoning_output_tokens"),
        cache_read: n("cached_input_tokens"),
        cache_write: n("cache_write_input_tokens"),
    }
}

/// One line, from JSON to rows.
fn interpret(
    sid: &str,
    line_no: u64,
    raw: &str,
    complete: bool,
    st: &mut State,
    report: &mut Report,
    sink: &mut dyn FnMut(Event),
) {
    if raw.trim().is_empty() {
        return;
    }
    let v: Value = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(e) => {
            report.malformed += 1;
            report.scraps += 1;
            let said = if complete {
                format!("a line whose JSON this build could not read ({e})")
            } else {
                format!(
                    "the last line of the rollout is incomplete ({e}) — which is what a Codex \
                     turn being written looks like"
                )
            };
            sink(Event::Scrap(Scrap {
                source_session: sid.to_string(),
                line: line_no,
                uuid: String::new(),
                ts_ms: 0,
                tag: "<unparseable>".to_string(),
                said,
            }));
            return;
        }
    };
    let ty = v
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("<no type>")
        .to_string();
    *report.by_type.entry(ty.clone()).or_default() += 1;
    let ts_ms = v
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_ts)
        .unwrap_or(0);
    let payload = &v["payload"];
    let uuid = payload
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| payload.get("call_id").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();

    match ty.as_str() {
        // Codex's own metadata and bookkeeping: read for the listing and the spend, never rows.
        "session_meta" | "turn_context" | "world_state" | "harness" | "compacted" => {}
        "token_usage_record" => {
            let usage = &payload["usage"];
            if usage.is_object() {
                report.tokens = tokens_of(usage);
            }
        }
        "event_msg" => {
            if payload.get("type").and_then(Value::as_str) == Some("token_count")
                && let Some(usage) = payload.pointer("/info/total_token_usage")
                && usage.is_object()
            {
                report.tokens = tokens_of(usage);
            }
        }
        "response_item" => response_item(sid, line_no, &uuid, ts_ms, payload, st, report, sink),
        other => {
            *report.unknown_types.entry(other.to_string()).or_default() += 1;
            say_once(
                st,
                report,
                sink,
                sid,
                line_no,
                &uuid,
                ts_ms,
                other,
                format!(
                    "a `{other}` line this build does not read — counted in the report and \
                     said here once, rather than silently dropped"
                ),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn response_item(
    sid: &str,
    line_no: u64,
    uuid: &str,
    ts_ms: u64,
    payload: &Value,
    st: &mut State,
    report: &mut Report,
    sink: &mut dyn FnMut(Event),
) {
    match payload.get("type").and_then(Value::as_str).unwrap_or("") {
        "message" => message_item(sid, line_no, uuid, ts_ms, payload, st, report, sink),
        "reasoning" => {
            let text = joined_text(payload.get("content"))
                .or_else(|| joined_text(payload.get("summary")))
                .unwrap_or_default();
            if text.trim().is_empty() {
                return;
            }
            report.reasoning += 1;
            emit_row(
                sid,
                line_no,
                uuid,
                ts_ms,
                TranscriptItem::Reasoning {
                    text,
                    field: ReasoningField::ReasoningContent,
                    truncated: false,
                },
                report,
                sink,
            );
        }
        "function_call" | "custom_tool_call" => {
            let call_id = payload
                .get("call_id")
                .and_then(Value::as_str)
                .or_else(|| payload.get("id").and_then(Value::as_str))
                .unwrap_or("call")
                .to_string();
            let raw_name = payload.get("name").and_then(Value::as_str).unwrap_or("");
            if raw_name.is_empty() {
                return;
            }
            let raw_arguments = payload
                .get("arguments")
                .or_else(|| payload.get("input"))
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_string();
            let (name, arguments) = map_call(raw_name, &raw_arguments);
            st.tools.insert(call_id.clone(), name.clone());
            emit_row(
                sid,
                line_no,
                uuid,
                ts_ms,
                TranscriptItem::Assistant {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: call_id,
                        name,
                        arguments,
                    }],
                    truncated: false,
                },
                report,
                sink,
            );
        }
        "function_call_output" | "custom_tool_call_output" => {
            let call_id = payload
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("call")
                .to_string();
            let name = match st.tools.get(&call_id) {
                Some(n) => n.clone(),
                None => {
                    report.unpaired_results += 1;
                    "tool".to_string()
                }
            };
            let text = flatten_output(payload.get("output"));
            let outcome = outcome_of(&text);
            emit_row(
                sid,
                line_no,
                uuid,
                ts_ms,
                TranscriptItem::ToolResult {
                    call_id,
                    name,
                    outcome,
                    payload: text,
                    edits: Vec::new(),
                    origin: None,
                    // An imported row carries no media; whether this head should store another
                    // tool's screenshots is the attachment work's question.
                    media: None,
                    blobs: Vec::new(),
                    ran_ms: None,
                    decision: None,
                },
                report,
                sink,
            );
        }
        "web_search_call" => {
            let id = payload
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("web_search")
                .to_string();
            let query = payload
                .pointer("/action/query")
                .and_then(Value::as_str)
                .or_else(|| payload.get("query").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            st.tools.insert(id.clone(), "web_search".to_string());
            emit_row(
                sid,
                line_no,
                uuid,
                ts_ms,
                TranscriptItem::Assistant {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: id.clone(),
                        name: "web_search".into(),
                        arguments: serde_json::json!({ "query": query }).to_string(),
                    }],
                    truncated: false,
                },
                report,
                sink,
            );
            emit_row(
                sid,
                line_no,
                uuid,
                ts_ms,
                TranscriptItem::ToolResult {
                    call_id: id,
                    name: "web_search".into(),
                    outcome: ToolOutcome::Ok,
                    payload: String::new(),
                    edits: Vec::new(),
                    origin: None,
                    media: None,
                    blobs: Vec::new(),
                    ran_ms: None,
                    decision: None,
                },
                report,
                sink,
            );
        }
        other => {
            let key = format!("response_item:{other}");
            *report.unknown_types.entry(key.clone()).or_default() += 1;
            say_once(
                st,
                report,
                sink,
                sid,
                line_no,
                uuid,
                ts_ms,
                &key,
                format!(
                    "a `{other}` response item this build does not read — counted and said, \
                     not dropped"
                ),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn message_item(
    sid: &str,
    line_no: u64,
    uuid: &str,
    ts_ms: u64,
    payload: &Value,
    st: &mut State,
    report: &mut Report,
    sink: &mut dyn FnMut(Event),
) {
    let role = payload.get("role").and_then(Value::as_str).unwrap_or("");
    match role {
        "assistant" => {
            let mut texts = blocks_text(payload, &["output_text", "text", "input_text"]);
            texts.extend(refusals(payload));
            for text in texts {
                if text.trim().is_empty() {
                    continue;
                }
                emit_row(
                    sid,
                    line_no,
                    uuid,
                    ts_ms,
                    TranscriptItem::Assistant {
                        text,
                        tool_calls: Vec::new(),
                        truncated: false,
                    },
                    report,
                    sink,
                );
            }
        }
        "user" => match who_of(payload) {
            Who::Injected(why) => {
                report.injected += 1;
                let key = format!("injected:{why}");
                say_once(
                    st,
                    report,
                    sink,
                    sid,
                    line_no,
                    uuid,
                    ts_ms,
                    &key,
                    format!(
                        "a harness-injected message ({why}) is Codex's own context, not a \
                         conversation row — counted and left out"
                    ),
                );
            }
            who => {
                for text in blocks_text(payload, &["input_text", "text", "output_text"]) {
                    if text.trim().is_empty() {
                        continue;
                    }
                    if let Some(tag) = harness_frame(&text) {
                        report.injected += 1;
                        let key = format!("injected:{tag}");
                        say_once(
                            st,
                            report,
                            sink,
                            sid,
                            line_no,
                            uuid,
                            ts_ms,
                            &key,
                            format!(
                                "a `<{tag}>` message is Codex's own context, not a conversation \
                                 row — counted and left out"
                            ),
                        );
                        continue;
                    }
                    let speaker = match &who {
                        Who::Agent => Speaker::Agent,
                        Who::Peer(from) => Speaker::Peer { from: from.clone() },
                        _ => Speaker::Operator,
                    };
                    emit_row(
                        sid,
                        line_no,
                        uuid,
                        ts_ms,
                        TranscriptItem::User {
                            parts: vec![UserPart::Text { text }],
                            speaker,
                        },
                        report,
                        sink,
                    );
                }
                for b in payload
                    .get("content")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "input_text" | "text" | "output_text" => {}
                        "input_image" => {
                            say_once(
                                st,
                                report,
                                sink,
                                sid,
                                line_no,
                                uuid,
                                ts_ms,
                                "image",
                                "a picture in a Codex message — this importer carries no \
                                 pictures: the bytes would ride every prompt rebuild"
                                    .to_string(),
                            );
                        }
                        other => {
                            let key = format!("user:{other}");
                            *report.unknown_types.entry(key.clone()).or_default() += 1;
                            say_once(
                                st,
                                report,
                                sink,
                                sid,
                                line_no,
                                uuid,
                                ts_ms,
                                &key,
                                format!(
                                    "a `{other}` block in a Codex message, which this build \
                                     does not read — counted and said, not dropped"
                                ),
                            );
                        }
                    }
                }
            }
        },
        "developer" | "system" => {
            report.injected += 1;
            let key = format!("injected:{role}");
            say_once(
                st,
                report,
                sink,
                sid,
                line_no,
                uuid,
                ts_ms,
                &key,
                format!(
                    "a `{role}` message is Codex's own instructions, not a conversation row — \
                     counted and left out"
                ),
            );
        }
        other => {
            let key = format!("message:{other}");
            *report.unknown_types.entry(key.clone()).or_default() += 1;
            say_once(
                st,
                report,
                sink,
                sid,
                line_no,
                uuid,
                ts_ms,
                &key,
                format!(
                    "a `{other}` role message in Codex's rollout, which this build does not \
                     read — counted and said"
                ),
            );
        }
    }
}

/// Say a fact about a line *type* once, at its first line.
#[allow(clippy::too_many_arguments)]
fn say_once(
    st: &mut State,
    report: &mut Report,
    sink: &mut dyn FnMut(Event),
    sid: &str,
    line_no: u64,
    uuid: &str,
    ts_ms: u64,
    tag: &str,
    said: String,
) {
    if !st.said.insert(tag.to_string()) {
        return;
    }
    report.scraps += 1;
    sink(Event::Scrap(Scrap {
        source_session: sid.to_string(),
        line: line_no,
        uuid: uuid.to_string(),
        ts_ms,
        tag: tag.to_string(),
        said,
    }));
}

#[allow(clippy::too_many_arguments)]
fn emit_row(
    sid: &str,
    line_no: u64,
    uuid: &str,
    ts_ms: u64,
    item: TranscriptItem,
    report: &mut Report,
    sink: &mut dyn FnMut(Event),
) {
    report.rows += 1;
    sink(Event::Row(Row {
        source_session: sid.to_string(),
        line: line_no,
        uuid: uuid.to_string(),
        ts_ms,
        item,
    }));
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
