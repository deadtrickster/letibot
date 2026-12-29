//! `letibot-fold-bench` — the tier-1 fidelity benchmark for rolling compaction.
//!
//! It replays cuts of real sessions against a door: at a cut the history BEFORE the cut is
//! seated, the fold runs on it, and the model's next action is asked for under the full prompt
//! and again under the compacted base. Both answers are scored against the action the recorded
//! conversation took next, and the identifiers the next three exchanges used that the record
//! does not name are counted.
//!
//! ```text
//! letibot-fold-bench export --store <dir|file> [--session ID | --all] --out DIR
//! letibot-fold-bench run --from DIR --providers FILE --door NAME [--model M] [--window N]
//!                        [--cuts K | --at i,j,..] [--max-output N] [--scratch DIR]
//!                        [--out FILE.jsonl] [--summary FILE.json]
//! ```
//!
//! `export` reads a store READ-ONLY and writes one JSON file per session into `DIR`: the
//! session's current transcript id, its parent and model, its stable prefix (`system`,
//! `tools_json`), and every row as `{seq, kind, created_at, item}`.
//!
//! `run` loads those files, and for each cut seats the exported prefix and the history before
//! the cut on a scratch harness, asks the door for the next action under the FULL prompt, runs
//! today's fold on the same door, and asks again under the compacted prompt.
//!
//! # The providers file
//!
//! `--providers FILE` is the file the door is resolved from (`cfg.providers_file = Some(FILE)`);
//! the box's `~/.config/letibot/providers.toml` is never read. Every request the benchmark
//! makes goes at BATCH priority, so pin the door in that scratch file:
//!
//! ```toml
//! [provider.darwin]
//! protocol = "chat-completions"
//! key = "sk-not-needed"
//! model = "darwin-180b"
//! url = "http://127.0.0.1:8089/v1/chat/completions"
//! hosting = "self"
//! priority = "batch"
//! window = 262144
//! ```
//!
//! A door named in the file is required: no `--door` is refused with a sentence. The scratch
//! store is a fresh temp directory unless `--scratch` names one, and a cut's store is removed
//! when the temp directory was ours.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_sessionlog::hub::Hub;
use letibot_tokencore::store::split;
use letibot_tokencore::{Archived, Store};
use letibot_transcript::TranscriptItem;
use letibot_turn::fidelity::{Facts, identifiers};
use serde::{Deserialize, Serialize};

use crate::config::{Config, ProviderConfig};
use crate::dialect::Dialect;
use crate::harness::{Harness, Parts};

/// The exchanges of history a cut needs before it: a cut with fewer has no conversation to fold.
pub const MIN_HISTORY_EXCHANGES: usize = 3;

/// How many exchanges after a cut the forward-reference check reads.
pub const NEXT_EXCHANGES: usize = 3;

/// The cap a benchmark request asks a door for when `--max-output` is not given.
pub const DEFAULT_MAX_OUTPUT: u32 = 512;

/// How many cuts of a transcript `--cuts` asks for when it is not given.
pub const DEFAULT_CUTS: usize = 3;

const USAGE: &str = "\
letibot-fold-bench — the tier-1 fidelity benchmark for rolling compaction

  letibot-fold-bench export --store <dir|file> [--session ID | --all] --out DIR
  letibot-fold-bench run --from DIR --providers FILE --door NAME [--model M] [--window N]
                         [--cuts K | --at i,j,..] [--max-output N] [--scratch DIR]
                         [--out FILE.jsonl] [--summary FILE.json] [--arm fold|rolling]
  letibot-fold-bench --help

export  writes one JSON file per session into DIR, read-only from the store: the session's
        current transcript, its stable prefix and every row. Nothing is written to the store.
run     replays cuts of the exported transcripts against one door: at each cut the history
        before the cut is seated on a scratch harness and the model's next action is asked
        for under the full prompt and again under the compacted base, both scored against
        the action the recorded conversation took. --arm rolling writes the chunk records
        first (rolling compaction L1) and folds at the wall from them.

--providers FILE names the door's providers.toml (never ~/.config/letibot/providers.toml).
Every request the benchmark makes must go at BATCH priority, so pin the door in that file:

  [provider.darwin]
  protocol = \"chat-completions\"
  key = \"sk-not-needed\"
  model = \"darwin-180b\"
  url = \"http://127.0.0.1:8089/v1/chat/completions\"
  hosting = \"self\"
  priority = \"batch\"
  window = 262144

A door named by --door is required. The scratch store is a fresh temp directory unless
--scratch names one.";

/// One exported row as the file holds it: the store's kind and clock beside the item itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Row {
    pub seq: u32,
    pub kind: String,
    pub created_at: i64,
    pub item: TranscriptItem,
}

/// The on-disk shape of an export: the session's current transcript, its prefix, and every row.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct TranscriptFile {
    session_id: String,
    transcript_id: String,
    parent_transcript_id: Option<String>,
    dialect_sha: String,
    model_id: String,
    system: String,
    tools_json: Vec<String>,
    items: Vec<Row>,
}

/// One exported conversation as the benchmark loads it: the prefix it spoke and its rows.
#[derive(Debug, Clone)]
pub struct Transcript {
    pub session_id: String,
    pub transcript_id: String,
    pub parent_transcript_id: Option<String>,
    pub dialect_sha: String,
    pub model_id: String,
    pub system: String,
    pub tools_json: Vec<String>,
    pub items: Vec<TranscriptItem>,
}

impl Transcript {
    /// Read one export file: its prefix, its ids, and its rows flattened to items.
    pub fn load(path: &Path) -> Result<Transcript, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file: TranscriptFile =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Transcript {
            session_id: file.session_id,
            transcript_id: file.transcript_id,
            parent_transcript_id: file.parent_transcript_id,
            dialect_sha: file.dialect_sha,
            model_id: file.model_id,
            system: file.system,
            tools_json: file.tools_json,
            items: file.items.into_iter().map(|r| r.item).collect(),
        })
    }
}

/// The index handle of a store path: one read-only connection to a single file, or to a data
/// directory's shared index through any project file it holds.
fn open_index(store: &Path) -> Result<Store, String> {
    if store.is_file() {
        return Store::open_reader(store).map_err(|e| format!("{}: {e}", store.display()));
    }
    if !store.is_dir() {
        return Err(format!(
            "{}: no such store file or directory",
            store.display()
        ));
    }
    match first_project_key(store) {
        Some(key) => match Store::open_set_reader(store, &key) {
            Ok(s) => Ok(s),
            // A directory mid-transition is read as its legacy single file, which still holds
            // every table the index query needs.
            Err(e) => match Store::open_reader(&split::shared_path(store)) {
                Ok(s) => Ok(s),
                Err(_) => Err(format!("{}: {e}", store.display())),
            },
        },
        None => Store::open_reader(&split::shared_path(store))
            .map_err(|e| format!("{}: {e}", store.display())),
    }
}

/// Any project file's key in `dir`, so a listing can attach the split's routing.
fn first_project_key(dir: &Path) -> Option<String> {
    let mut keys: Vec<String> = std::fs::read_dir(dir.join(split::PROJECTS_DIR))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".db").map(str::to_string)
        })
        .collect();
    keys.sort();
    keys.into_iter().next()
}

/// The read-only store holding one session's transcript and prefix: the single file itself, or
/// the data directory's project file that session is carved into.
fn open_session_store(store: &Path, session: &str) -> Result<Store, String> {
    if store.is_file() {
        return Store::open_reader(store).map_err(|e| format!("{}: {e}", store.display()));
    }
    let index = open_index(store)?;
    match index
        .session_project(session)
        .map_err(|e| format!("{}: {e}", store.display()))?
    {
        Some(key) => {
            Store::open_set_reader(store, &key).map_err(|e| format!("{}: {e}", store.display()))
        }
        None => Store::open_reader(&split::shared_path(store))
            .map_err(|e| format!("{}: {e}", store.display())),
    }
}

/// Export one session's current transcript and prefix to `<out>/<session>.json`, read-only.
pub fn export(store: &Path, session: &str, out: &Path) -> Result<PathBuf, String> {
    let index = open_index(store)?;
    let meta = index
        .session(session)
        .map_err(|e| format!("{}: {e}", store.display()))?
        .ok_or_else(|| format!("{}: no session {session}", store.display()))?;
    let tstore = open_session_store(store, session)?;
    let transcript_id = tstore
        .current_transcript_id(session)
        .map_err(|e| format!("{session}: {e}"))?
        .ok_or_else(|| format!("session {session} has no transcript"))?;
    let parent = tstore
        .parent_of(&transcript_id)
        .map_err(|e| format!("{transcript_id}: {e}"))?;
    let prefix_id = tstore
        .transcript_prefix_id(&transcript_id)
        .map_err(|e| format!("{transcript_id}: {e}"))?
        .ok_or_else(|| format!("transcript {transcript_id} names no stable prefix"))?;
    let prefix = tstore
        .stable_prefix_record(&prefix_id)
        .map_err(|e| format!("stable prefix {prefix_id}: {e}"))?;
    let rows = tstore
        .recall_rows(&transcript_id, usize::MAX)
        .map_err(|e| format!("{transcript_id}: {e}"))?;
    let mut items = Vec::with_capacity(rows.len());
    for (seq, kind, json, created_at) in rows {
        let item: TranscriptItem = serde_json::from_str(&json)
            .map_err(|e| format!("row {seq} of {transcript_id}: {e}"))?;
        items.push(Row {
            seq,
            kind,
            created_at,
            item,
        });
    }
    let file = TranscriptFile {
        session_id: session.to_string(),
        transcript_id,
        parent_transcript_id: parent,
        dialect_sha: prefix.dialect_sha,
        model_id: meta.model_id,
        system: prefix.system,
        tools_json: prefix.tools_json,
        items,
    };
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let path = out.join(format!("{session}.json"));
    let text = serde_json::to_string_pretty(&file).map_err(|e| format!("{session}: {e}"))?;
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// Export every session the store's index holds (archived ones included) into `out`.
pub fn export_all(store: &Path, out: &Path) -> Result<Vec<PathBuf>, String> {
    let index = open_index(store)?;
    let sessions = index
        .list_sessions_archived(Archived::Any)
        .map_err(|e| format!("{}: {e}", store.display()))?;
    let mut paths = Vec::with_capacity(sessions.len());
    for s in sessions {
        paths.push(export(store, &s.id, out)?);
    }
    Ok(paths)
}

/// Whether `items[i]` opens an assistant turn: a Reasoning or Assistant row whose predecessor
/// is neither, so a reasoning block and the assistant message after it are one turn.
fn starts_turn(items: &[TranscriptItem], i: usize) -> bool {
    let turn_row = |item: &TranscriptItem| {
        matches!(
            item,
            TranscriptItem::Reasoning { .. } | TranscriptItem::Assistant { .. }
        )
    };
    turn_row(&items[i]) && (i == 0 || !turn_row(&items[i - 1]))
}

/// The cut points: indices where an assistant turn begins, spread evenly over the candidates,
/// each with at least [`MIN_HISTORY_EXCHANGES`] exchanges of history before it.
pub fn cuts(items: &[TranscriptItem], k: usize) -> Vec<usize> {
    if k == 0 {
        return Vec::new();
    }
    let starts: Vec<usize> = (0..items.len())
        .filter(|&i| starts_turn(items, i))
        .collect();
    let candidates: Vec<usize> = starts
        .into_iter()
        .enumerate()
        .filter(|(n, _)| *n >= MIN_HISTORY_EXCHANGES)
        .map(|(_, i)| i)
        .collect();
    let n = candidates.len();
    if n == 0 {
        return Vec::new();
    }
    if k >= n {
        return candidates;
    }
    if k == 1 {
        return vec![candidates[n / 2]];
    }
    (0..k).map(|j| candidates[j * (n - 1) / (k - 1)]).collect()
}

/// The rows of the next `n` exchanges from `cut`: one exchange is an assistant turn's reasoning
/// and assistant rows and the tool results that answer it, ending before the next assistant
/// turn or user row. A user row ends the exchange it follows and does not open the next one.
pub fn exchanges_after(items: &[TranscriptItem], cut: usize, n: usize) -> &[TranscriptItem] {
    let cut = cut.min(items.len());
    if cut >= items.len() || n == 0 {
        return &items[cut..cut];
    }
    let mut exchanges = 1usize;
    let mut i = cut + 1;
    while i < items.len() {
        if matches!(items[i], TranscriptItem::User { .. }) {
            if exchanges >= n {
                break;
            }
            i += 1;
            continue;
        }
        if starts_turn(items, i) {
            if exchanges >= n {
                break;
            }
            exchanges += 1;
        }
        i += 1;
    }
    &items[cut..i]
}

/// What one side of the comparison did: the calls it proposed and whether it ended on text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub calls: Vec<(String, String)>,
    pub text_ended_turn: bool,
}

impl Action {
    /// The action a recorded row names: an `Assistant` row's calls, or its text when it called
    /// nothing.
    pub fn of_item(item: &TranscriptItem) -> Action {
        match item {
            TranscriptItem::Assistant {
                text, tool_calls, ..
            } => Action {
                calls: tool_calls
                    .iter()
                    .map(|c| (c.name.clone(), c.arguments.clone()))
                    .collect(),
                text_ended_turn: tool_calls.is_empty() && !text.trim().is_empty(),
            },
            _ => Action::default(),
        }
    }

    /// The action a door's answer names.
    pub fn of_completion(c: &letibot_backend::Completion) -> Action {
        Action {
            calls: c
                .tool_calls
                .iter()
                .map(|t| (t.name.clone(), t.arguments.clone()))
                .collect(),
            text_ended_turn: c.tool_calls.is_empty() && !c.text.trim().is_empty(),
        }
    }
}

/// How the arm's first call compares to the recorded action's first call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Agreement {
    BothNoCall,
    SameCall,
    SameToolOtherArgs,
    OtherTool,
    ArmNoCall,
    RecordedNoCall,
}

impl Agreement {
    /// The two sides agree on what to do: both ended with text, or both made the same call.
    pub fn agreed(self) -> bool {
        matches!(self, Agreement::BothNoCall | Agreement::SameCall)
    }

    /// The arm chose the recorded tool, whether or not its arguments match.
    pub fn tool_agreed(self) -> bool {
        self.agreed() || matches!(self, Agreement::SameToolOtherArgs)
    }
}

/// Compare the two actions' first calls: the same tool name, and the arguments equal as JSON
/// values (a key order difference is not a different call).
pub fn agreement(recorded: &Action, arm: &Action) -> Agreement {
    match (recorded.calls.first(), arm.calls.first()) {
        (None, None) => Agreement::BothNoCall,
        (None, Some(_)) => Agreement::RecordedNoCall,
        (Some(_), None) => Agreement::ArmNoCall,
        (Some(r), Some(a)) => {
            if r.0 != a.0 {
                Agreement::OtherTool
            } else if json_eq(&r.1, &a.1) {
                Agreement::SameCall
            } else {
                Agreement::SameToolOtherArgs
            }
        }
    }
}

/// Whether two argument strings are the same JSON value; unreadable text is compared trimmed.
fn json_eq(a: &str, b: &str) -> bool {
    match (
        serde_json::from_str::<serde_json::Value>(a),
        serde_json::from_str::<serde_json::Value>(b),
    ) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.trim() == b.trim(),
    }
}

/// The share of the recorded call's argument keys the arm's call carries with equal values.
/// One side having no call scores 1 when both have none and 0 against a call.
pub fn arg_match(recorded: &Action, arm: &Action) -> f64 {
    match (recorded.calls.first(), arm.calls.first()) {
        (None, None) => 1.0,
        (None, Some(_)) | (Some(_), None) => 0.0,
        (Some(r), Some(a)) => {
            let (Ok(rv), Ok(av)) = (
                serde_json::from_str::<serde_json::Value>(&r.1),
                serde_json::from_str::<serde_json::Value>(&a.1),
            ) else {
                return (r.1.trim() == a.1.trim()) as u8 as f64;
            };
            let (Some(ro), Some(ao)) = (rv.as_object(), av.as_object()) else {
                return (rv == av) as u8 as f64;
            };
            if ro.is_empty() {
                return 1.0;
            }
            let same = ro.iter().filter(|(k, v)| ao.get(*k) == Some(*v)).count();
            same as f64 / ro.len() as f64
        }
    }
}

/// An item's text as an identifier reader sees it: its body, plus a call's argument text, where
/// the paths a call names live.
fn item_text(item: &TranscriptItem) -> String {
    let mut text = letibot_sessionlog::view::body_of(item);
    if let TranscriptItem::Assistant { tool_calls, .. } = item {
        for c in tool_calls {
            text.push('\n');
            text.push_str(&c.arguments);
        }
    }
    text
}

/// Every distinct identifier a run of rows spells, in order.
fn identifiers_of(items: &[TranscriptItem]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in items {
        for id in identifiers(&item_text(item)) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// Lower case with every run of whitespace one space: the comparison `Facts::measure` makes.
fn flat(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The references the next exchanges make that the history also held: the paths and commands
/// `Facts::of` reads from both, plus the identifiers both rows spell.
pub fn forward_refs(history: &[TranscriptItem], next: &[TranscriptItem]) -> Vec<String> {
    let was = Facts::of(history);
    let uses = Facts::of(next);
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &String| {
        if !out.contains(s) {
            out.push(s.clone());
        }
    };
    for f in uses.files.iter().filter(|f| was.files.contains(f)) {
        push(f);
    }
    for c in uses.commands.iter().filter(|c| was.commands.contains(c)) {
        push(c);
    }
    let had = identifiers_of(history);
    for id in identifiers_of(next) {
        if had.contains(&id) {
            push(&id);
        }
    }
    out
}

/// The references the next exchanges use that the history held and the summary text does not
/// name: what the fold dropped from the record a reader would need next.
pub fn forward_misses(
    history: &[TranscriptItem],
    summary_text: &str,
    next: &[TranscriptItem],
) -> Vec<String> {
    let hay = flat(summary_text);
    forward_refs(history, next)
        .into_iter()
        .filter(|r| {
            let needle = flat(r);
            !needle.is_empty() && !hay.contains(&needle)
        })
        .collect()
}

/// The recorded action at a cut: the first `Assistant` row of the exchange the cut opens (the
/// cut itself may be its `Reasoning` row), or an empty action when there is none.
fn recorded_action(items: &[TranscriptItem], cut: usize) -> Action {
    if cut >= items.len() {
        return Action::default();
    }
    let end = {
        let next = exchanges_after(items, cut, 1);
        cut + next.len()
    };
    items[cut..end]
        .iter()
        .find(|i| matches!(i, TranscriptItem::Assistant { .. }))
        .map(Action::of_item)
        .unwrap_or_else(|| Action::of_item(&items[cut]))
}

/// The text of the rows a fold left as `System` notes: the record the compacted prompt opens on.
fn record_text(items: &[TranscriptItem]) -> String {
    items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::System { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One arm's answer: what the door proposed, how long it took and how it scored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArmResult {
    pub prompt_tokens: Option<u64>,
    pub wall_ms: u64,
    /// From the request to the first token of any kind: the wait a person sees.
    #[serde(default)]
    pub first_token_ms: Option<u64>,
    pub action: Action,
    pub agreement: Agreement,
    pub arg_match: f64,
}

/// One cut's whole result: both arms against the recorded action, and what the fold cost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CutResult {
    pub session: String,
    pub transcript: String,
    pub cut: usize,
    pub history_items: usize,
    pub history_bytes: usize,
    pub door: String,
    pub model: String,
    pub window: Option<u64>,
    pub full: ArmResult,
    /// A fold that failed is `Err`; the cut still scores the full arm.
    pub compacted: Result<ArmResult, String>,
    pub fold_ms: u64,
    pub summary_chars: usize,
    pub tail_items: usize,
    /// Whether the compacted base still ends with the history's last row.
    pub tail_holds_trigger: bool,
    pub recorded: Action,
    pub forward_refs: usize,
    pub forward_misses: Vec<String>,
    pub agreed_full: bool,
    pub agreed_compacted: bool,
    pub tool_agreed_full: bool,
    pub tool_agreed_compacted: bool,
    /// What the arm did besides the fold, and how much of the request survived it.
    #[serde(default)]
    pub arm: ArmCost,
}

/// Which fold the benchmark runs at each cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Arm {
    /// Today's fold: one summary turn at the wall.
    #[default]
    Fold,
    /// Rolling compaction L1: chunk records written first, as the session's pauses would have, then
    /// a wall that composes its base from them.
    Rolling,
}

/// One cut's costs outside the agreement: the pieces run before the wall, how the wall folded, and
/// the request bytes the fold kept unchanged from the front.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmCost {
    /// `fold` or `rolling`.
    pub arm: String,
    /// `summary-turn` (today's), `composed` (from chunk records), or `fold-fallback`.
    pub wall: String,
    /// The chunk pieces' own time, which a session spends in its pauses rather than at the wall.
    pub background_ms: u64,
    pub chunk_requests: usize,
    pub chunks_written: usize,
    pub chunks_refused: usize,
    /// The conversation's messages before and after the fold (system prompt and tools left out), as
    /// the door's body serialises them, and how many bytes of whole messages lead both unchanged:
    /// what a byte-matching server reuses past the head.
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub prefix_kept_bytes: u64,
}

struct Ask {
    action: Action,
    prompt_tokens: Option<u64>,
    wall_ms: u64,
    first_token_ms: Option<u64>,
}

/// The conversation's messages as the door serialises them, one string per message, with no
/// system prompt and no tools: the door's body when it can show one, else the items themselves.
/// The head is left out because the benchmark seats an exported prompt that its own daemon
/// re-seats at any fold, which no session speaking its daemon's own prompt does.
fn wire_messages(h: &Harness, door: &dyn MessagesBackend) -> Vec<String> {
    let req = TurnRequest {
        system: "",
        tools_json: &[],
        items: h.items(),
        tail: &[],
        max_output_tokens: None,
        thinking: None,
        json: false,
    };
    if let Some(body) = door.probe_body(&req)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&body)
        && let Some(msgs) = v.get("messages").and_then(|m| m.as_array())
    {
        return msgs.iter().map(|m| m.to_string()).collect();
    }
    h.items()
        .iter()
        .map(|i| serde_json::to_string(i).unwrap_or_default())
        .collect()
}

/// Bytes of whole conversation messages that lead both lists unchanged.
pub fn prefix_kept(before: &[String], after: &[String]) -> u64 {
    before
        .iter()
        .zip(after)
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a.len() as u64)
        .sum()
}

fn conversation_bytes(msgs: &[String]) -> u64 {
    msgs.iter().map(|m| m.len() as u64).sum()
}

/// Ask a door for the next action under the prompt the harness speaks now.
fn ask(h: &Harness, door: &dyn MessagesBackend, max_output: u32) -> Ask {
    let system = h.provider_system();
    let req = TurnRequest {
        system: &system,
        tools_json: h.bench_tools_json(),
        items: h.items(),
        tail: &[],
        max_output_tokens: Some(max_output),
        thinking: None,
        json: false,
    };
    let started = Instant::now();
    let mut first: Option<u64> = None;
    let out = door.complete(&req, &mut |d| {
        if first.is_none()
            && matches!(
                d,
                letibot_backend::Delta::Text(_)
                    | letibot_backend::Delta::Reasoning(_)
                    | letibot_backend::Delta::ToolCall { .. }
            )
        {
            first = Some(started.elapsed().as_millis() as u64);
        }
        StreamFlow::Continue
    });
    let wall_ms = started.elapsed().as_millis() as u64;
    match out {
        Ok(c) => Ask {
            action: Action::of_completion(&c),
            prompt_tokens: Some(c.cost.prompt_tokens),
            wall_ms,
            first_token_ms: first,
        },
        Err(_) => Ask {
            action: Action::default(),
            prompt_tokens: None,
            wall_ms,
            first_token_ms: None,
        },
    }
}

/// Replay one cut: seat the prefix, append the history, ask under the full prompt, fold on the
/// harness's own door, ask again under the compacted base, and score both arms. The harness must
/// hold the same adapter as `door` (`Harness::bench_set_door`), because the fold runs on it.
pub fn run_one(
    h: &mut Harness,
    door: &dyn MessagesBackend,
    t: &Transcript,
    cut: usize,
    max_output: u32,
) -> CutResult {
    run_arm(h, door, t, cut, max_output, Arm::Fold)
}

/// [`run_one`] with the fold chosen. The rolling arm writes the chunk records first, through
/// whatever rolling door the harness holds (`Harness::rolling_set_door`), then folds at the wall.
pub fn run_arm(
    h: &mut Harness,
    door: &dyn MessagesBackend,
    t: &Transcript,
    cut: usize,
    max_output: u32,
    arm: Arm,
) -> CutResult {
    let cut = cut.min(t.items.len());
    let history: &[TranscriptItem] = &t.items[..cut];
    let recorded = recorded_action(&t.items, cut);
    let entry = CutResult {
        session: t.session_id.clone(),
        transcript: t.transcript_id.clone(),
        cut,
        history_items: history.len(),
        history_bytes: history.iter().map(|i| i.bytes()).sum(),
        door: door.name().to_string(),
        model: door.model().to_string(),
        window: h.config().context_window,
        full: ArmResult {
            prompt_tokens: None,
            wall_ms: 0,
            first_token_ms: None,
            action: Action::default(),
            agreement: Agreement::BothNoCall,
            arg_match: 0.0,
        },
        compacted: Err(String::new()),
        fold_ms: 0,
        summary_chars: 0,
        tail_items: 0,
        tail_holds_trigger: false,
        recorded: recorded.clone(),
        forward_refs: 0,
        forward_misses: Vec::new(),
        agreed_full: false,
        agreed_compacted: false,
        tool_agreed_full: false,
        tool_agreed_compacted: false,
        arm: ArmCost::default(),
    };

    // The prefix first, then the history, so the fold has the conversation the record was cut
    // from and the full arm is asked under the prompt the model actually spoke.
    let mut setup: Option<String> = None;
    if let Err(e) = h.bench_seat_prefix(t.system.clone(), t.tools_json.clone()) {
        setup = Some(format!("seating the prompt: {e}"));
    }
    if setup.is_none() {
        let mut held: Vec<TranscriptItem> = Vec::new();
        for item in history {
            if let Err(e) = h.import_row(item.clone(), &mut held) {
                setup = Some(format!("appending the history: {e}"));
                break;
            }
        }
        if setup.is_none()
            && let Err(e) = h.flush_imported(&mut held)
        {
            setup = Some(format!("appending the history: {e}"));
        }
    }

    let full_ask = ask(h, door, max_output);
    let full_agreement = agreement(&recorded, &full_ask.action);
    let full_arg = arg_match(&recorded, &full_ask.action);
    // The door's count of the full prompt is the measurement every live round leaves a session
    // with: without it the window stays in door tokens while the ledger counts bytes.
    if let Some(n) = full_ask.prompt_tokens.filter(|n| *n > 0) {
        h.config_mut().ledger_scale = Some((h.sent_len(), n));
    }
    let full = ArmResult {
        prompt_tokens: full_ask.prompt_tokens,
        wall_ms: full_ask.wall_ms,
        first_token_ms: full_ask.first_token_ms,
        action: full_ask.action,
        agreement: full_agreement,
        arg_match: full_arg,
    };

    let mut cost = ArmCost {
        arm: match arm {
            Arm::Fold => "fold",
            Arm::Rolling => "rolling",
        }
        .into(),
        ..ArmCost::default()
    };
    if arm == Arm::Rolling && setup.is_none() {
        h.rolling_force(true);
        let caught = h.rolling_catch_up();
        cost.background_ms = caught.wall_ms;
        cost.chunk_requests = caught.requests;
        cost.chunks_written = caught.written;
        cost.chunks_refused = caught.refused;
    }
    let before_msgs = wire_messages(h, door);
    let fold_started = Instant::now();
    let folded = match setup {
        Some(e) => Err(e),
        None => h.compact().map_err(|e| e.to_string()),
    };
    let fold_ms = fold_started.elapsed().as_millis() as u64;
    if let Ok(report) = &folded {
        let after_msgs = wire_messages(h, door);
        cost.before_bytes = conversation_bytes(&before_msgs);
        cost.after_bytes = conversation_bytes(&after_msgs);
        cost.prefix_kept_bytes = prefix_kept(&before_msgs, &after_msgs);
        let same = before_msgs
            .iter()
            .zip(&after_msgs)
            .take_while(|(a, b)| a == b)
            .count();
        if let (Some(a), Some(b)) = (before_msgs.get(same), after_msgs.get(same)) {
            let clip = |s: &str| s.chars().take(160).collect::<String>();
            eprintln!(
                "  fold-bench: {same} leading entr(ies) unchanged; the first change:\n    before {}\n    after  {}",
                clip(a),
                clip(b)
            );
        }
        cost.wall = if report.summary_turn.turn_id.ends_with("#rolling") {
            "composed"
        } else if arm == Arm::Rolling {
            "fold-fallback"
        } else {
            "summary-turn"
        }
        .into();
    }

    let (compacted, summary_chars, tail_items, tail_holds_trigger, record) = match folded {
        Ok(report) => {
            let summary_chars = report.summary_turn.summary.chars().count();
            let tail_items = report.fork.tail_items;
            let record = record_text(h.items());
            let tail_holds_trigger = h.items().last() == history.last();
            let post_ask = ask(h, door, max_output);
            let post_agreement = agreement(&recorded, &post_ask.action);
            let post_arg = arg_match(&recorded, &post_ask.action);
            let arm = ArmResult {
                prompt_tokens: post_ask.prompt_tokens,
                wall_ms: post_ask.wall_ms,
                first_token_ms: post_ask.first_token_ms,
                action: post_ask.action,
                agreement: post_agreement,
                arg_match: post_arg,
            };
            (
                Ok(arm),
                summary_chars,
                tail_items,
                tail_holds_trigger,
                record,
            )
        }
        Err(e) => (Err(e), 0, 0, false, String::new()),
    };

    let next = exchanges_after(&t.items, cut, NEXT_EXCHANGES);
    let refs = forward_refs(history, next);
    let misses = forward_misses(history, &record, next);
    let (agreed_compacted, tool_agreed_compacted) = match &compacted {
        Ok(a) => (a.agreement.agreed(), a.agreement.tool_agreed()),
        Err(_) => (false, false),
    };
    CutResult {
        full: full.clone(),
        agreed_full: full.agreement.agreed(),
        tool_agreed_full: full.agreement.tool_agreed(),
        compacted,
        fold_ms,
        summary_chars,
        tail_items,
        tail_holds_trigger,
        forward_refs: refs.len(),
        forward_misses: misses,
        agreed_compacted,
        tool_agreed_compacted,
        arm: cost,
        ..entry
    }
}

/// One arm's summary over the cuts it ran.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmSummary {
    pub n: usize,
    pub agreed: usize,
    pub tool_agreed: usize,
    pub mean_arg_match: Option<f64>,
    pub mean_prompt_tokens: Option<f64>,
}

/// The benchmark's summary over every cut.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub cuts: usize,
    pub folds_failed: usize,
    pub full: ArmSummary,
    pub compacted: ArmSummary,
    pub mean_forward_misses: Option<f64>,
    pub mean_fold_ms: Option<f64>,
    /// The wait at the first request after the fold, and before it under the full prompt.
    #[serde(default)]
    pub mean_first_token_ms_full: Option<f64>,
    #[serde(default)]
    pub mean_first_token_ms_compacted: Option<f64>,
    /// Cuts whose wall composed its base from chunk records, and the pieces' own time.
    #[serde(default)]
    pub composed: usize,
    #[serde(default)]
    pub mean_background_ms: Option<f64>,
    #[serde(default)]
    pub chunk_requests: usize,
    /// Per mille of the folded request's bytes that lead it unchanged from before the fold.
    #[serde(default)]
    pub mean_prefix_kept_per_mille: Option<f64>,
}

/// Summarise a run: per arm the agreement share and means, plus the fold's own costs.
pub fn summary(results: &[CutResult]) -> Summary {
    let mean = |xs: &[f64]| -> Option<f64> {
        (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
    };
    let mut full = ArmSummary::default();
    let mut compacted = ArmSummary::default();
    let mut full_arg = Vec::new();
    let mut full_tokens = Vec::new();
    let mut comp_arg = Vec::new();
    let mut comp_tokens = Vec::new();
    let mut misses = Vec::new();
    let mut folds = Vec::new();
    let mut folds_failed = 0usize;
    let mut ft_full = Vec::new();
    let mut ft_comp = Vec::new();
    let mut background = Vec::new();
    let mut kept = Vec::new();
    let mut composed = 0usize;
    let mut chunk_requests = 0usize;
    for r in results {
        if let Some(ms) = r.full.first_token_ms {
            ft_full.push(ms as f64);
        }
        if let Ok(Some(ms)) = r.compacted.as_ref().map(|c| c.first_token_ms) {
            ft_comp.push(ms as f64);
        }
        if r.arm.arm == "rolling" {
            background.push(r.arm.background_ms as f64);
        }
        if r.arm.after_bytes > 0 {
            kept.push(r.arm.prefix_kept_bytes as f64 * 1000.0 / r.arm.after_bytes as f64);
        }
        composed += (r.arm.wall == "composed") as usize;
        chunk_requests += r.arm.chunk_requests;
        full.n += 1;
        full.agreed += r.agreed_full as usize;
        full.tool_agreed += r.tool_agreed_full as usize;
        full_arg.push(r.full.arg_match);
        if let Some(t) = r.full.prompt_tokens {
            full_tokens.push(t as f64);
        }
        match &r.compacted {
            Ok(c) => {
                compacted.n += 1;
                compacted.agreed += r.agreed_compacted as usize;
                compacted.tool_agreed += r.tool_agreed_compacted as usize;
                comp_arg.push(c.arg_match);
                if let Some(t) = c.prompt_tokens {
                    comp_tokens.push(t as f64);
                }
            }
            Err(_) => folds_failed += 1,
        }
        misses.push(r.forward_misses.len() as f64);
        folds.push(r.fold_ms as f64);
    }
    full.mean_arg_match = mean(&full_arg);
    full.mean_prompt_tokens = mean(&full_tokens);
    compacted.mean_arg_match = mean(&comp_arg);
    compacted.mean_prompt_tokens = mean(&comp_tokens);
    Summary {
        cuts: results.len(),
        folds_failed,
        full,
        compacted,
        mean_forward_misses: mean(&misses),
        mean_fold_ms: mean(&folds),
        mean_first_token_ms_full: mean(&ft_full),
        mean_first_token_ms_compacted: mean(&ft_comp),
        composed,
        mean_background_ms: mean(&background),
        chunk_requests,
        mean_prefix_kept_per_mille: mean(&kept),
    }
}

impl Summary {
    /// The table a person reads.
    pub fn table(&self) -> String {
        let num = |v: Option<f64>, places: usize| -> String {
            match v {
                Some(v) => format!("{v:.places$}"),
                None => "-".to_string(),
            }
        };
        let row = |name: &str, a: &ArmSummary, arg: Option<f64>, tokens: Option<f64>| {
            format!(
                "{name}  n={}  agreed={}  tool_agreed={}  mean_arg_match={}  mean_prompt_tokens={}\n",
                a.n,
                a.agreed,
                a.tool_agreed,
                num(arg, 3),
                num(tokens, 0),
            )
        };
        format!(
            "cuts={} folds_failed={}\n{}{}mean_forward_misses={} mean_fold_ms={}\n\
             mean_first_token_ms full={} compacted={}\n\
             composed={} chunk_requests={} mean_background_ms={} mean_prefix_kept_per_mille={}\n",
            self.cuts,
            self.folds_failed,
            row(
                "full     ",
                &self.full,
                self.full.mean_arg_match,
                self.full.mean_prompt_tokens
            ),
            row(
                "compacted",
                &self.compacted,
                self.compacted.mean_arg_match,
                self.compacted.mean_prompt_tokens
            ),
            num(self.mean_forward_misses, 2),
            num(self.mean_fold_ms, 1),
            num(self.mean_first_token_ms_full, 0),
            num(self.mean_first_token_ms_compacted, 0),
            self.composed,
            self.chunk_requests,
            num(self.mean_background_ms, 0),
            num(self.mean_prefix_kept_per_mille, 0),
        )
    }
}

/// The shell's entry: the process exit code, `2` for a refusal with its sentence.
pub fn run(args: &[String]) -> i32 {
    match dispatch(args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("letibot-fold-bench: {e}");
            2
        }
    }
}

fn dispatch(args: &[String]) -> Result<(), String> {
    let Some(cmd) = args.first() else {
        return Err("no command: say `export` or `run` (`--help` for usage)".into());
    };
    match cmd.as_str() {
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        "export" => export_cli(&args[1..]),
        "run" => run_cli(&args[1..]),
        other => Err(format!(
            "unknown command {other}: say `export` or `run` (`--help` for usage)"
        )),
    }
}

fn export_cli(args: &[String]) -> Result<(), String> {
    let mut store: Option<PathBuf> = None;
    let mut session: Option<String> = None;
    let mut all = false;
    let mut out: Option<PathBuf> = None;
    let mut it = args.iter().cloned();
    while let Some(arg) = it.next() {
        let mut next = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--store" => store = Some(PathBuf::from(next()?)),
            "--session" => session = Some(next()?),
            "--all" => all = true,
            "--out" => out = Some(PathBuf::from(next()?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let store = store.ok_or("--store is required")?;
    let out = out.ok_or("--out is required")?;
    match (session, all) {
        (Some(_), true) => Err("name --session ID or --all, not both".into()),
        (None, false) => {
            Err("name the session with --session ID, or export them all with --all".into())
        }
        (Some(id), false) => {
            let path = export(&store, &id, &out)?;
            println!("wrote {}", path.display());
            Ok(())
        }
        (None, true) => {
            let paths = export_all(&store, &out)?;
            for path in paths {
                println!("wrote {}", path.display());
            }
            Ok(())
        }
    }
}

fn run_cli(args: &[String]) -> Result<(), String> {
    let mut from: Option<PathBuf> = None;
    let mut providers: Option<PathBuf> = None;
    let mut door: Option<String> = None;
    let mut model: Option<String> = None;
    let mut window: Option<u64> = None;
    let mut count = DEFAULT_CUTS;
    let mut at: Option<Vec<usize>> = None;
    let mut max_output = DEFAULT_MAX_OUTPUT;
    let mut scratch: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut summary_path: Option<PathBuf> = None;
    let mut arm = Arm::Fold;
    let mut it = args.iter().cloned();
    while let Some(arg) = it.next() {
        let mut next = || it.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--from" => from = Some(PathBuf::from(next()?)),
            "--providers" => providers = Some(PathBuf::from(next()?)),
            "--door" => door = Some(next()?),
            "--model" => model = Some(next()?),
            "--window" => window = Some(next()?.parse().map_err(|e| format!("--window: {e}"))?),
            "--cuts" => count = next()?.parse().map_err(|e| format!("--cuts: {e}"))?,
            "--at" => {
                let raw = next()?;
                let mut picked = Vec::new();
                for part in raw.split(',').filter(|p| !p.trim().is_empty()) {
                    picked.push(
                        part.trim()
                            .parse()
                            .map_err(|e| format!("--at: {part}: {e}"))?,
                    );
                }
                at = Some(picked);
            }
            "--max-output" => {
                max_output = next()?.parse().map_err(|e| format!("--max-output: {e}"))?
            }
            "--scratch" => scratch = Some(PathBuf::from(next()?)),
            "--out" => out = Some(PathBuf::from(next()?)),
            "--summary" => summary_path = Some(PathBuf::from(next()?)),
            "--arm" => {
                arm = match next()?.as_str() {
                    "fold" => Arm::Fold,
                    "rolling" => Arm::Rolling,
                    other => return Err(format!("--arm: {other} is not fold or rolling")),
                }
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let from = from.ok_or("--from DIR is required")?;
    let providers = providers.ok_or("--providers FILE is required")?;
    if !providers.is_file() {
        return Err(format!(
            "{}: no providers file named by --providers",
            providers.display()
        ));
    }
    let door = match door {
        Some(d) if !d.trim().is_empty() => d,
        _ => {
            return Err(
                "no door named: pass --door NAME with an entry in the providers file".into(),
            );
        }
    };

    let mut transcripts = load_transcripts(&from)?;
    if transcripts.is_empty() {
        return Err(format!("{}: no exported session files", from.display()));
    }
    transcripts.sort_by(|a, b| a.session_id.cmp(&b.session_id));

    let ours = scratch.is_none();
    let base = match &scratch {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join(format!(
            "letibot-fold-bench-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )),
    };
    std::fs::create_dir_all(&base).map_err(|e| format!("{}: {e}", base.display()))?;

    let mut results: Vec<CutResult> = Vec::new();
    let mut run_no = 0usize;
    for t in &transcripts {
        let picked: Vec<usize> = match &at {
            Some(list) => list
                .iter()
                .copied()
                .filter(|&i| i < t.items.len())
                .collect(),
            None => cuts(&t.items, count),
        };
        for cut in picked {
            let dir = base.join(format!("cut-{run_no}"));
            run_no += 1;
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let mut h = open_harness(
                &dir,
                &t.session_id,
                &providers,
                &door,
                model.as_deref(),
                window,
            )?;
            let boxed = h
                .bench_take_door()
                .ok_or_else(|| format!("the door {door} was built but the harness holds none"))?;
            let shared: Arc<dyn MessagesBackend> = Arc::from(boxed);
            h.bench_set_door(Box::new(SharedDoor(shared.clone())));
            h.rolling_set_door(Arc::new(SharedDoor(shared.clone())));
            let result = run_arm(&mut h, shared.as_ref(), t, cut, max_output, arm);
            println!(
                "{} cut {}: full={:?} compacted={}",
                t.session_id,
                cut,
                result.full.agreement,
                match &result.compacted {
                    Ok(a) => format!("{:?}", a.agreement),
                    Err(e) => format!("fold failed: {e}"),
                }
            );
            results.push(result);
        }
    }

    let sum = summary(&results);
    let jsonl: Vec<String> = results
        .iter()
        .map(|r| serde_json::to_string(r).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    match &out {
        Some(path) => {
            std::fs::write(path, jsonl.join("\n") + "\n")
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        None => {
            for line in &jsonl {
                println!("{line}");
            }
        }
    }
    println!("{}", sum.table());
    let sum_json = serde_json::to_string_pretty(&sum).map_err(|e| e.to_string())?;
    match &summary_path {
        Some(path) => {
            std::fs::write(path, sum_json).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        None => println!("{sum_json}"),
    }
    if ours {
        let _ = std::fs::remove_dir_all(&base);
    }
    Ok(())
}

/// The exported files of a directory, each parsed.
fn load_transcripts(from: &Path) -> Result<Vec<Transcript>, String> {
    let dir = std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let mut paths: Vec<PathBuf> = dir
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    paths.iter().map(|p| Transcript::load(p)).collect()
}

/// A scratch harness for one cut: a fresh single-file store, the exported prefix seated by
/// `run_one`, and the real door built from the named providers file.
fn open_harness(
    dir: &Path,
    session: &str,
    providers: &Path,
    door: &str,
    model: Option<&str>,
    window: Option<u64>,
) -> Result<Harness, String> {
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).map_err(|e| format!("{}: {e}", workspace.display()))?;
    let mut cfg = Config::for_this_box(&workspace);
    cfg.dialect = Dialect::Qwen;
    cfg.store = Some(dir.join("sessions.db"));
    cfg.logs_root = Some(dir.join("logs"));
    cfg.socket = dir.join("bench.sock");
    cfg.session_id = session.to_string();
    cfg.vocab_gguf = None;
    cfg.context_window = window;
    cfg.providers_file = Some(providers.to_path_buf());
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    let parts = Parts::load(&cfg).map_err(|e| e.to_string())?;
    let hub = Hub::new(session);
    let mut h = Harness::open(&parts, cfg, hub).map_err(|e| e.to_string())?;
    h.set_provider(Some(ProviderConfig {
        name: door.to_string(),
        model: model.map(str::to_string),
        api_key: None,
        thinking: false,
    }))
    .map_err(|e| format!("{door}: {e}"))?;
    // The operator's number wins over the door's own window, as `--context-window` does.
    if let Some(w) = window {
        h.config_mut().context_window = Some(w);
    }
    Ok(h)
}

/// A door shared between the fold the harness runs and the benchmark's own arm: `Harness` owns
/// its adapter as a box, so the one adapter is held in an `Arc` and boxed twice.
pub(crate) struct SharedDoor(pub(crate) Arc<dyn MessagesBackend>);

impl MessagesBackend for SharedDoor {
    fn caps(&self) -> letibot_backend::BackendCaps {
        self.0.caps()
    }
    fn name(&self) -> &str {
        self.0.name()
    }
    fn model(&self) -> &str {
        self.0.model()
    }
    fn authority(&self) -> String {
        self.0.authority()
    }
    fn progress_on_the_stream(&self) -> bool {
        self.0.progress_on_the_stream()
    }
    fn thinking_off_reshapes_the_prompt(&self) -> bool {
        self.0.thinking_off_reshapes_the_prompt()
    }
    fn probe_body(&self, req: &TurnRequest<'_>) -> Option<String> {
        self.0.probe_body(req)
    }
    fn first_byte_deadline(&self) -> Option<std::time::Duration> {
        self.0.first_byte_deadline()
    }
    fn answers_now(&self) -> bool {
        self.0.answers_now()
    }
    fn complete(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0.complete(req, on_delta)
    }
    fn complete_thoughtless(
        &self,
        req: &TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0.complete_thoughtless(req, on_delta)
    }
}

#[cfg(test)]
mod tests;
