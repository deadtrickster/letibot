//! Claude Code conversations on this box, read-only, as a session kind of their own (`claude-code`).
//!
//! * `GET /v1/claude-code/sessions` lists `~/.claude/projects/<project>/<id>.jsonl`, newest first.
//! * `GET /v1/claude-code/sessions/{id}/history?limit=&before=` is one page in the item shape of
//!   `/v1/sessions/{model}/history`. `seq` is the line's byte offset plus the row's index in the
//!   line, so `before` and `end` are byte offsets.
//! * `GET /v1/claude-code/sessions/{id}/events?since=<end>` streams `items` as complete lines land
//!   and `state` when `live` flips.
//!
//! The paging, the tail and the scrub are [`super::foreign`]'s; this file is what is Claude Code's
//! own: where the transcripts are, what a line becomes and what a listing row says.

use std::collections::HashSet;
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use letibot_claude::{Event, LineReader, Source, is_session_id};
use letibot_tokencore::store::item_kind;
use serde_json::{Value, json};

use super::Server;
use super::foreign::{self, Foreign, Reader, Refusal, RowOut};

pub const PATH_CLAUDE_CODE_SESSIONS: &str = "/v1/claude-code/sessions";
pub const HISTORY_TAIL: &str = "/history";
pub const EVENTS_TAIL: &str = "/events";

/// The session kind a row names, beside letibot's own sessions.
pub const KIND: &str = "claude-code";

pub use super::foreign::scrub;

/// The kind this file supplies to the shared paging engine.
pub(crate) struct Claude;

impl Foreign for Claude {
    const KIND: &'static str = KIND;
    const PREFIX: &'static str = "cc-";
    fn reader() -> Box<dyn Reader> {
        Box::new(ClaudeReader(LineReader::new()))
    }
    fn live() -> HashSet<String> {
        live_sessions()
    }
}

struct ClaudeReader(LineReader);

impl Reader for ClaudeReader {
    fn feed(&mut self, id: &str, line_no: u64, raw: &str, out: &mut dyn FnMut(RowOut)) {
        self.0.line(id, line_no, raw, &mut |e| {
            if let Event::Row(r) = e {
                let json = serde_json::to_string(&r.item).unwrap_or_default();
                out(RowOut {
                    kind: item_kind(&r.item),
                    json: scrub(&json),
                    ts: r.ts_ms,
                });
            }
        });
    }
}

/// A tail of one transcript, for this module's own tests.
#[cfg(test)]
pub(crate) type Tail = foreign::Tail<Claude>;

/// The directory this server reads, or `None` when there is none: Claude Code is not installed here.
fn projects_dir() -> Option<PathBuf> {
    letibot_claude::default_projects_dir().filter(|d| d.is_dir())
}

/// Routes under `/v1/claude-code/`. Answers `true` when the path was one of them.
pub fn route(
    stream: &mut TcpStream,
    server: &Server,
    method: &str,
    path: &str,
    path_and_query: &str,
) -> bool {
    foreign::route_sessions::<Claude, _, _>(
        stream,
        method,
        path,
        path_and_query,
        PATH_CLAUDE_CODE_SESSIONS,
        locate,
        || {
            let dir = projects_dir();
            let live = live_sessions();
            list(dir.as_deref(), &server.host, &live)
                .map(|rows| json!({ "sessions": rows }))
                .map_err(|why| (500, "projects_unreadable", why))
        },
    )
}

fn locate(id: &str) -> Result<PathBuf, Refusal> {
    if !is_session_id(id) {
        return Err((
            400,
            "bad_id",
            "a Claude Code session id is a uuid".to_string(),
        ));
    }
    let no_session = || {
        (
            404,
            "no_session",
            format!("no Claude Code session `{id}` on this box"),
        )
    };
    let dir = projects_dir().ok_or_else(no_session)?;
    Source::open(&dir)
        .and_then(|s| s.locate(id))
        .map_err(|_| no_session())
}

/// The list rows, newest first. A box without Claude Code lists nothing rather than failing.
pub fn list(dir: Option<&Path>, host: &str, live: &HashSet<String>) -> Result<Vec<Value>, String> {
    let Some(dir) = dir else {
        return Ok(Vec::new());
    };
    let src = Source::open(dir).map_err(|e| e.to_string())?;
    let metas = src.sessions().map_err(|e| e.to_string())?;
    Ok(metas
        .into_iter()
        .filter(|m| is_session_id(&m.id))
        .map(|m| {
            let title = m
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| scrub(&m.first));
            json!({
                "kind": KIND,
                "id": m.id,
                "model_id": format!("{}{}", Claude::PREFIX, m.id),
                "host": host,
                "title": title,
                "first": scrub(&m.first),
                "cwd": m.cwd,
                "project": m.project,
                "git_branch": m.git_branch,
                "model": m.model,
                "version": m.version,
                "bytes": m.bytes,
                "last_activity_ms": m.mtime_ms,
                "live": live.contains(&m.id),
            })
        })
        .collect())
}

/// One page of a transcript, for this module's own tests: the shared engine's.
#[cfg(test)]
pub(crate) fn page(
    path: &Path,
    id: &str,
    before: Option<u64>,
    limit: usize,
) -> Result<Value, String> {
    foreign::page::<Claude>(path, id, before, limit)
}

/// Session ids a Claude Code process holds right now on this box (`letibot_claude::live`).
pub fn live_sessions() -> HashSet<String> {
    letibot_claude::live::sessions(None)
}

#[cfg(test)]
mod tests;
