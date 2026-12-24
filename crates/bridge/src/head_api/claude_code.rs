//! Claude Code conversations on this box, read-only, as a session kind of their own (`claude-code`).
//!
//! * `GET /v1/claude-code/sessions` lists `~/.claude/projects/<project>/<id>.jsonl`, newest first.
//! * `GET /v1/claude-code/sessions/{id}/history?limit=&before=` is one page in the item shape of
//!   `/v1/sessions/{model}/history`. `seq` is the line's byte offset plus the row's index in the
//!   line, so `before` and `end` are byte offsets.
//! * `GET /v1/claude-code/sessions/{id}/events?since=<end>` streams `items` as complete lines land
//!   and `state` when `live` flips.
//!
//! Pages are read backwards in growing windows: a coordinator's transcript passes a gigabyte.
//! Nothing here writes a transcript or starts a process.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use letibot_claude::{Event, LineReader, Source, is_session_id};
use letibot_tokencore::store::item_kind;
use serde_json::{Value, json};

use super::{HistoryRow, Server, api_error, history_items_of, query_param, reply};

pub const PATH_CLAUDE_CODE_SESSIONS: &str = "/v1/claude-code/sessions";
pub const HISTORY_TAIL: &str = "/history";
pub const EVENTS_TAIL: &str = "/events";

/// The session kind a row names, beside letibot's own sessions.
pub const KIND: &str = "claude-code";

const PAGE_DEFAULT: usize = 50;
const PAGE_MAX: usize = 200;
/// The first window a page reads, grown fourfold until it holds a page or reaches the top.
const WINDOW_FIRST: u64 = 1 << 20;
const WINDOW_MAX: u64 = 256 << 20;
/// Read above a window and dropped, so a result whose call is just above still has its name.
const STATE_PAD: u64 = 256 << 10;
/// Rows a tail keeps behind its position, for the call a later result names.
const TAIL_CONTEXT: usize = 256;
const TAIL_POLL: Duration = Duration::from_millis(500);
const LIVE_POLL: Duration = Duration::from_secs(5);
const KEEPALIVE: Duration = Duration::from_secs(15);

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
    let Some(rest) = path.strip_prefix(PATH_CLAUDE_CODE_SESSIONS) else {
        return false;
    };
    if method != "GET" {
        super::openai_error(stream, 405, "wrong method");
        return true;
    }
    if rest.is_empty() {
        let dir = projects_dir();
        let live = live_sessions();
        match list(dir.as_deref(), &server.host, &live) {
            Ok(rows) => reply::json(stream, 200, None, &json!({ "sessions": rows })),
            Err(why) => api_error(stream, 500, "projects_unreadable", &why),
        }
        return true;
    }
    let Some(rest) = rest.strip_prefix('/') else {
        return false;
    };
    let (id, tail) = match rest.split_once('/') {
        Some((id, tail)) => (id, format!("/{tail}")),
        None => (rest, String::new()),
    };
    let path = match locate(id) {
        Ok(path) => path,
        Err((status, code, why)) => {
            api_error(stream, status, code, &why);
            return true;
        }
    };
    match tail.as_str() {
        HISTORY_TAIL => match history_route(&path, id, path_and_query) {
            Ok(page) => reply::json(stream, 200, None, &page),
            Err((status, code, why)) => api_error(stream, status, code, &why),
        },
        EVENTS_TAIL => events_route(stream, &path, id, path_and_query),
        _ => api_error(
            stream,
            404,
            "no_route",
            &format!("no route {PATH_CLAUDE_CODE_SESSIONS}/{rest}"),
        ),
    }
    true
}

type Refusal = (u16, &'static str, String);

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
                "model_id": format!("cc-{}", m.id),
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

fn history_route(path: &Path, id: &str, path_and_query: &str) -> Result<Value, Refusal> {
    let limit = match query_param(path_and_query, "limit") {
        None => PAGE_DEFAULT,
        Some(raw) => raw
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                (
                    400,
                    "bad_request",
                    format!("`limit` is a row count, not `{raw}`"),
                )
            })?,
    }
    .min(PAGE_MAX);
    let before = match query_param(path_and_query, "before") {
        None => None,
        Some(raw) => Some(raw.parse::<u64>().map_err(|_| {
            (
                400,
                "bad_request",
                format!("`before` is a byte offset, not `{raw}`"),
            )
        })?),
    };
    page(path, id, before, limit).map_err(|e| (500, "transcript_unreadable", e))
}

/// One row as the mapping reads it, owned: `seq`, kind, item JSON, time.
#[derive(Debug, Clone)]
struct Owned {
    seq: u64,
    kind: &'static str,
    json: String,
    ts: u64,
}

fn as_rows(rows: &[Owned]) -> Vec<HistoryRow<'_>> {
    rows.iter()
        .map(|r| (r.seq, r.kind, r.json.as_str(), r.ts))
        .collect()
}

/// The complete lines in `[start, end)` with their offsets. A window that begins mid-line skips
/// to the next line; a last line with no newline is one Claude Code is still writing.
fn lines_in(path: &Path, start: u64, end: u64) -> Result<(Vec<(u64, String)>, u64), String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let from = start.saturating_sub(1);
    f.seek(SeekFrom::Start(from)).map_err(|e| e.to_string())?;
    let mut buf = Vec::with_capacity((end - from) as usize);
    f.take(end - from)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let mut at = 0usize;
    if start > 0 {
        // The byte before `start` says whether `start` is a line start.
        match buf.iter().position(|b| *b == b'\n') {
            Some(nl) => at = nl + 1,
            None => return Ok((Vec::new(), start)),
        }
    }
    let mut out = Vec::new();
    let mut done = from + at as u64;
    while at < buf.len() {
        let Some(len) = buf[at..].iter().position(|b| *b == b'\n') else {
            break;
        };
        let line = String::from_utf8_lossy(&buf[at..at + len]).into_owned();
        out.push((from + at as u64, line));
        at += len + 1;
        done = from + at as u64;
    }
    Ok((out, done))
}

/// Feeds lines to the reader and keeps every row, `seq` being the line's offset plus its index.
fn rows_of(id: &str, lines: &[(u64, String)], reader: &mut LineReader) -> Vec<Owned> {
    let mut out = Vec::new();
    for (off, line) in lines {
        let mut k = 0u64;
        reader.line(id, *off, line, &mut |e| {
            if let Event::Row(r) = e {
                let json = serde_json::to_string(&r.item).unwrap_or_default();
                out.push(Owned {
                    seq: off + k,
                    kind: item_kind(&r.item),
                    json: scrub(&json),
                    ts: r.ts_ms,
                });
                k += 1;
            }
        });
    }
    out
}

/// One page: the newest `limit` items in lines that start before `before`, oldest first. A page
/// never splits a line, so `before` on the answer is a line start and the next page loses nothing.
pub(crate) fn page(
    path: &Path,
    id: &str,
    before: Option<u64>,
    limit: usize,
) -> Result<Value, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let transcript = format!("cc-{id}");
    let end = complete_end(path, len)?;
    let upto = before.unwrap_or(end).min(end);
    let mut window = WINDOW_FIRST;
    loop {
        let start = upto.saturating_sub(window);
        let pad = start.saturating_sub(STATE_PAD);
        let (lines, _) = lines_in(path, pad, upto)?;
        let mut reader = LineReader::new();
        let rows = rows_of(id, &lines, &mut reader);
        let scan = rows.iter().take_while(|r| r.seq < start).count();
        let items = history_items_of(&transcript, &as_rows(&rows), scan, rows.len() - scan);
        let top = start == 0;
        if items.len() >= limit || top || window >= WINDOW_MAX {
            let starts: Vec<u64> = lines.iter().map(|(o, _)| *o).collect();
            let line_of = |seq: u64| match starts.binary_search(&seq) {
                Ok(i) => starts[i],
                Err(i) => starts[i.saturating_sub(1)],
            };
            let mut cut = items.len().saturating_sub(limit);
            // Widen the cut to the start of the line it falls in.
            if cut > 0 {
                let line = line_of(items[cut]["seq"].as_u64().unwrap_or(0));
                while cut > 0 && items[cut - 1]["seq"].as_u64().unwrap_or(0) >= line {
                    cut -= 1;
                }
            }
            let next = if cut > 0 {
                Some(line_of(items[cut]["seq"].as_u64().unwrap_or(0)))
            } else if top {
                None
            } else {
                Some(start_line(&lines, start))
            };
            let items: Vec<Value> = items.into_iter().skip(cut).collect();
            return Ok(json!({
                "items": items,
                "before": next.filter(|n| *n > 0),
                "end": end,
                "total_bytes": len,
            }));
        }
        window = window.saturating_mul(4);
    }
}

/// The offset just past the last newline before `len`: a line after it is still being written.
fn complete_end(path: &Path, len: u64) -> Result<u64, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hi = len;
    while hi > 0 {
        let lo = hi.saturating_sub(64 << 10);
        f.seek(SeekFrom::Start(lo)).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; (hi - lo) as usize];
        f.read_exact(&mut buf).map_err(|e| e.to_string())?;
        if let Some(nl) = buf.iter().rposition(|b| *b == b'\n') {
            return Ok(lo + nl as u64 + 1);
        }
        hi = lo;
    }
    Ok(0)
}

/// The first line start at or after `start`, which is where a window's own lines begin.
fn start_line(lines: &[(u64, String)], start: u64) -> u64 {
    lines
        .iter()
        .map(|(o, _)| *o)
        .find(|o| *o >= start)
        .unwrap_or(start)
}

/// A tail from `since`: what is new is mapped with the rows just behind it as context.
pub(crate) struct Tail {
    id: String,
    path: PathBuf,
    pos: u64,
    reader: LineReader,
    context: Vec<Owned>,
}

impl Tail {
    pub(crate) fn open(path: &Path, id: &str, since: Option<u64>) -> Result<Tail, String> {
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let since = since.unwrap_or(len).min(len);
        let (lines, pos) = lines_in(path, since.saturating_sub(STATE_PAD), since)?;
        let mut reader = LineReader::new();
        let mut context = rows_of(id, &lines, &mut reader);
        let keep = context.len().saturating_sub(TAIL_CONTEXT);
        context.drain(..keep);
        Ok(Tail {
            id: id.to_string(),
            path: path.to_path_buf(),
            pos: if lines.is_empty() { since } else { pos },
            reader,
            context,
        })
    }

    /// The items in lines completed since the last call, and the new position.
    pub(crate) fn poll(&mut self) -> Result<(Vec<Value>, u64), String> {
        let len = std::fs::metadata(&self.path)
            .map_err(|e| e.to_string())?
            .len();
        if len <= self.pos {
            self.pos = self.pos.min(len);
            return Ok((Vec::new(), self.pos));
        }
        let (lines, pos) = lines_in(&self.path, self.pos, len)?;
        if lines.is_empty() {
            return Ok((Vec::new(), self.pos));
        }
        self.pos = pos;
        let fresh = rows_of(&self.id, &lines, &mut self.reader);
        let scan = self.context.len();
        let mut all = std::mem::take(&mut self.context);
        all.extend(fresh);
        let items = history_items_of(
            &format!("cc-{}", self.id),
            &as_rows(&all),
            scan,
            all.len() - scan,
        );
        let keep = all.len().saturating_sub(TAIL_CONTEXT);
        all.drain(..keep);
        self.context = all;
        Ok((items, self.pos))
    }
}

fn events_route(stream: &mut TcpStream, path: &Path, id: &str, path_and_query: &str) {
    let since = match query_param(path_and_query, "since") {
        None => None,
        Some(raw) => match raw.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => {
                return api_error(
                    stream,
                    400,
                    "bad_request",
                    &format!("`since` is a byte offset, not `{raw}`"),
                );
            }
        },
    };
    let mut tail = match Tail::open(path, id, since) {
        Ok(t) => t,
        Err(why) => return api_error(stream, 500, "transcript_unreadable", &why),
    };
    use crate::browser::http::{event, heartbeat};
    if reply::sse_head(stream).is_err() {
        return;
    }
    let mut live = live_sessions().contains(id);
    if event(stream, "state", &json!({ "live": live, "end": tail.pos })).is_err() {
        return;
    }
    let mut last_live = Instant::now();
    let mut last_sent = Instant::now();
    loop {
        std::thread::sleep(TAIL_POLL);
        match tail.poll() {
            Ok((items, end)) if !items.is_empty() => {
                if event(stream, "items", &json!({ "items": items, "end": end })).is_err() {
                    return;
                }
                last_sent = Instant::now();
            }
            Ok(_) => {}
            // The file went away: the stream ends and the client reopens or lists again.
            Err(_) => return,
        }
        if last_live.elapsed() >= LIVE_POLL {
            last_live = Instant::now();
            let now = live_sessions().contains(id);
            if now != live {
                live = now;
                if event(stream, "state", &json!({ "live": live, "end": tail.pos })).is_err() {
                    return;
                }
                last_sent = Instant::now();
            }
        }
        if last_sent.elapsed() >= KEEPALIVE {
            if heartbeat(stream).is_err() {
                return;
            }
            last_sent = Instant::now();
        }
    }
}

/// Session ids a Claude Code process holds right now on this box. Claude Code's own registry
/// (`claude agents --json --all`) answers first; the environment scan catches a build without it:
/// a process of this uid whose `CLAUDE_CODE_SESSION_ID` names the id and that descends from `claude`.
pub fn live_sessions() -> HashSet<String> {
    let proc_root = Path::new("/proc");
    let mut live = live_in(proc_root);
    if let Some(agents) = claude_agents() {
        live.extend(live_from_agents(&agents, |pid| {
            proc_root.join(pid.to_string()).exists()
        }));
    }
    live
}

const AGENTS_PATIENCE: Duration = Duration::from_secs(5);

/// `claude agents --json --all`, or `None` when there is no `claude` here or it does not answer.
fn claude_agents() -> Option<Value> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("claude")
        .args(["agents", "--json", "--all"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < AGENTS_PATIENCE => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    serde_json::from_str(&out).ok()
}

/// Which registry rows hold their session: an interactive one whose process is alive, and a
/// background one in any state but a finished one. Unknown states count as live, the safe side
/// for a writer that must never run a second process on a held session.
pub(crate) fn live_from_agents(agents: &Value, alive: impl Fn(u32) -> bool) -> HashSet<String> {
    const DONE: &[&str] = &[
        "stopped",
        "completed",
        "done",
        "failed",
        "killed",
        "finished",
    ];
    let mut out = HashSet::new();
    for row in agents.as_array().into_iter().flatten() {
        let Some(id) = row["sessionId"].as_str().filter(|id| is_session_id(id)) else {
            continue;
        };
        let held = match row["pid"].as_u64() {
            Some(pid) => u32::try_from(pid).is_ok_and(&alive),
            None => row["state"]
                .as_str()
                .is_some_and(|state| !DONE.contains(&state)),
        };
        if held {
            out.insert(id.to_string());
        }
    }
    out
}

fn live_in(proc_root: &Path) -> HashSet<String> {
    use std::os::unix::fs::MetadataExt;
    let mut out = HashSet::new();
    let Ok(me) = std::fs::metadata(proc_root.join("self")) else {
        return out;
    };
    let uid = me.uid();
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return out;
    };
    let mut parents: HashMap<u32, (u32, String)> = HashMap::new();
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if e.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(env) = std::fs::read(e.path().join("environ")) else {
            continue;
        };
        let Some(id) = env
            .split(|b| *b == 0)
            .find_map(|kv| kv.strip_prefix(b"CLAUDE_CODE_SESSION_ID="))
            .and_then(|v| std::str::from_utf8(v).ok())
            .filter(|v| is_session_id(v))
        else {
            continue;
        };
        if out.contains(id) {
            continue;
        }
        if descends_from_claude(proc_root, pid, &mut parents) {
            out.insert(id.to_string());
        }
    }
    out
}

fn descends_from_claude(
    proc_root: &Path,
    pid: u32,
    seen: &mut HashMap<u32, (u32, String)>,
) -> bool {
    let mut at = pid;
    for _ in 0..64 {
        if at <= 1 {
            return false;
        }
        let (ppid, comm) = match seen.get(&at) {
            Some(v) => v.clone(),
            None => {
                let Some(v) = stat_of(proc_root, at) else {
                    return false;
                };
                seen.insert(at, v.clone());
                v
            }
        };
        if comm == "claude" {
            return true;
        }
        at = ppid;
    }
    false
}

/// `(ppid, comm)` from `/proc/<pid>/stat`. The name sits in parentheses and may hold spaces.
fn stat_of(proc_root: &Path, pid: u32) -> Option<(u32, String)> {
    let s = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = s.get(open + 1..close)?.to_string();
    let ppid = s.get(close + 2..)?.split(' ').nth(1)?.parse().ok()?;
    Some((ppid, comm))
}

/// Token shapes replaced in what is served: display only, the transcript is never written.
const SECRET_PREFIXES: &[(&str, usize)] = &[
    ("sk-ant-", 20),
    ("sk-proj-", 20),
    ("sk-", 32),
    ("ghp_", 30),
    ("gho_", 30),
    ("ghs_", 30),
    ("github_pat_", 30),
    ("xoxb-", 20),
    ("xoxp-", 20),
    ("xoxa-", 20),
    ("glpat-", 20),
    ("AKIA", 16),
    ("Bearer ", 20),
];
const REDACTED: &str = "[redacted]";

/// `text` with credential-shaped words and private key blocks replaced by `[redacted]`. Token
/// characters never include a quote or a backslash, so a JSON string stays valid.
pub fn scrub(text: &str) -> String {
    let text = scrub_key_blocks(text);
    let bytes = text.as_bytes();
    let token = |b: u8| {
        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
    };
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut copied = 0;
    while i < bytes.len() {
        let boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        let hit = boundary
            .then(|| {
                SECRET_PREFIXES
                    .iter()
                    .find(|(p, _)| bytes[i..].starts_with(p.as_bytes()))
            })
            .flatten();
        if let Some((prefix, min)) = hit {
            let body = i + prefix.len();
            let mut j = body;
            while j < bytes.len() && token(bytes[j]) {
                j += 1;
            }
            if j - body >= *min {
                out.push_str(&text[copied..i]);
                out.push_str(prefix);
                out.push_str(REDACTED);
                copied = j;
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

fn scrub_key_blocks(text: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(b) = rest.find(BEGIN) {
        let after = &rest[b..];
        let header_end = after[BEGIN.len()..]
            .find("-----")
            .map(|e| e + BEGIN.len() + 5);
        let is_key = header_end.is_some_and(|h| after[..h].contains("PRIVATE KEY"));
        let tail = header_end.and_then(|h| {
            let e = after[h..].find(END)? + h;
            let close = after[e + END.len()..].find("-----")? + e + END.len() + 5;
            Some(close)
        });
        match (is_key, tail) {
            (true, Some(close)) => {
                out.push_str(&rest[..b]);
                out.push_str(REDACTED);
                rest = &after[close..];
            }
            _ => {
                out.push_str(&rest[..b + BEGIN.len()]);
                rest = &after[BEGIN.len()..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests;
