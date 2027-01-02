//! Codex rollouts on this box, read-only, as a session kind of their own (`codex`).
//!
//! * `GET /v1/codex/sessions` lists `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl`, newest first.
//! * `GET /v1/codex/sessions/{id}/history?limit=&before=` is one page in the item shape of
//!   `/v1/sessions/{model}/history`. `seq` is the line's byte offset plus the row's index in the
//!   line, so `before` and `end` are byte offsets.
//! * `GET /v1/codex/sessions/{id}/events?since=<end>` streams `items` as complete lines land and
//!   `state` when `live` flips; a Codex rollout on this box holds no process this daemon tracks,
//!   so `live` is `false` and is said rather than guessed.
//!
//! The paging, the tail and the scrub are [`super::foreign`]'s; this file is what is Codex's own:
//! where the rollouts are, what a line becomes and what a listing row says.

use std::collections::HashSet;
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use letibot_codex::{Event, LineReader, Source, is_session_id};
use letibot_tokencore::store::item_kind;
use serde_json::{Value, json};

use super::Server;
use super::foreign::{self, Foreign, Reader, Refusal, RowOut};

pub const PATH_CODEX_SESSIONS: &str = "/v1/codex/sessions";
pub const KIND: &str = "codex";

pub use super::foreign::scrub;

/// The kind this file supplies to the shared paging engine.
pub(crate) struct Codex;

impl Foreign for Codex {
    const KIND: &'static str = KIND;
    const PREFIX: &'static str = letibot_codex::IMPORT_PREFIX;
    fn reader() -> Box<dyn Reader> {
        Box::new(CodexReader(LineReader::new()))
    }
    fn live() -> HashSet<String> {
        // No Codex rollout on this box is held by a process this daemon knows: an empty set is the
        // fact, and a client reads `live: false` rather than a guess.
        HashSet::new()
    }
}

struct CodexReader(LineReader);

impl Reader for CodexReader {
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

/// A tail of one rollout, for this module's own tests.
#[cfg(test)]
pub(crate) type Tail = foreign::Tail<Codex>;

/// Where Codex keeps its rollouts, or `None` when it is not installed here.
fn codex_home() -> Option<PathBuf> {
    letibot_codex::default_codex_home().filter(|d| d.is_dir())
}

/// Routes under `/v1/codex/`. Answers `true` when the path was one of them.
pub fn route(
    stream: &mut TcpStream,
    server: &Server,
    method: &str,
    path: &str,
    path_and_query: &str,
) -> bool {
    foreign::route_sessions::<Codex, _, _>(
        stream,
        method,
        path,
        path_and_query,
        PATH_CODEX_SESSIONS,
        locate,
        || {
            let home = codex_home();
            let live = Codex::live();
            list(home.as_deref(), &server.host, &live)
                .map(|rows| json!({ "sessions": rows }))
                .map_err(|why| (500, "codex_unreadable", why))
        },
    )
}

fn locate(id: &str) -> Result<PathBuf, Refusal> {
    if !is_session_id(id) {
        return Err((400, "bad_id", "a Codex session id is a uuid".to_string()));
    }
    let no_session = || {
        (
            404,
            "no_session",
            format!("no Codex session `{id}` on this box"),
        )
    };
    let home = codex_home().ok_or_else(no_session)?;
    Source::open(&home)
        .and_then(|s| s.locate(id))
        .map_err(|_| no_session())
}

/// The list rows, newest first. A box without Codex lists nothing rather than failing.
pub fn list(home: Option<&Path>, host: &str, live: &HashSet<String>) -> Result<Vec<Value>, String> {
    let Some(home) = home else {
        return Ok(Vec::new());
    };
    let src = Source::open(home).map_err(|e| e.to_string())?;
    let metas = src.sessions().map_err(|e| e.to_string())?;
    Ok(metas
        .into_iter()
        .filter(|m| is_session_id(&m.id))
        .map(|m| {
            json!({
                "kind": KIND,
                "id": m.id,
                "model_id": format!("{}{}", Codex::PREFIX, m.id),
                "host": host,
                "title": scrub(&m.first),
                "first": scrub(&m.first),
                "cwd": m.cwd,
                "git_branch": m.git_branch,
                "model": m.model,
                "version": m.version,
                "provider": m.provider,
                "bytes": m.bytes,
                "last_activity_ms": m.mtime_ms,
                "live": live.contains(&m.id),
            })
        })
        .collect())
}

/// One page of a rollout, for this module's own tests: the shared engine's.
#[cfg(test)]
pub(crate) fn page(
    path: &Path,
    id: &str,
    before: Option<u64>,
    limit: usize,
) -> Result<Value, String> {
    foreign::page::<Codex>(path, id, before, limit)
}

#[cfg(test)]
mod tests;
