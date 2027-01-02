//! Foreign conversations on this box, read-only: one paging engine for the transcripts another
//! tool owns. A [`Foreign`] kind supplies its own row mapping ([`Reader`]), the prefix its
//! `model_id` carries and the ids it holds live; everything below is the same for every kind.
//!
//! Pages are read backwards in growing windows: a coordinator's transcript passes a gigabyte.
//! Nothing here writes a transcript or starts a process.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom};
use std::marker::PhantomData;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{HistoryRow, history_items_of, query_param, reply};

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

/// One foreign conversation format: what its rows are called, what its `model_id` carries, how a
/// line becomes rows, and which ids a process holds right now.
pub(crate) trait Foreign: 'static {
    /// The session kind a row names, beside letibot's own.
    const KIND: &'static str;
    /// The mark a `model_id` carries before the id - `--session`'s own spelling.
    const PREFIX: &'static str;
    fn reader() -> Box<dyn Reader>;
    fn live() -> HashSet<String>;
}

/// One row, as the mapping reads it.
pub(crate) struct RowOut {
    pub kind: &'static str,
    pub json: String,
    pub ts: u64,
}

/// Feeds one line of a foreign file to its own crate's reader and hands back the rows it made.
pub(crate) trait Reader {
    fn feed(&mut self, id: &str, line_no: u64, raw: &str, out: &mut dyn FnMut(RowOut));
}

/// A refusal a route answers with: status, code and why.
pub(crate) type Refusal = (u16, &'static str, String);

/// The routes under a kind's session path: list, history, events. The list is the caller's, since
/// every kind's metadata differs; the rest is this file.
fn history_route<K: Foreign>(
    path: &Path,
    id: &str,
    path_and_query: &str,
) -> Result<Value, Refusal> {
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
    page::<K>(path, id, before, limit).map_err(|e| (500, "transcript_unreadable", e))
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
/// to the next line; a last line with no newline is one the tool is still writing.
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

/// Feeds lines to the kind's reader and keeps every row, `seq` being the line's offset plus its
/// index in the line.
fn rows_of<K: Foreign>(id: &str, lines: &[(u64, String)], reader: &mut dyn Reader) -> Vec<Owned> {
    let mut out = Vec::new();
    for (off, line) in lines {
        let mut k = 0u64;
        reader.feed(id, *off, line, &mut |r| {
            out.push(Owned {
                seq: off + k,
                kind: r.kind,
                json: r.json,
                ts: r.ts,
            });
            k += 1;
        });
    }
    out
}

/// One page: the newest `limit` items in lines that start before `before`, oldest first. A page
/// never splits a line, so `before` on the answer is a line start and the next page loses nothing.
pub(crate) fn page<K: Foreign>(
    path: &Path,
    id: &str,
    before: Option<u64>,
    limit: usize,
) -> Result<Value, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let transcript = format!("{}{id}", K::PREFIX);
    let end = complete_end(path, len)?;
    let upto = before.unwrap_or(end).min(end);
    let mut window = WINDOW_FIRST;
    loop {
        let start = upto.saturating_sub(window);
        let pad = start.saturating_sub(STATE_PAD);
        let (lines, _) = lines_in(path, pad, upto)?;
        let mut reader = K::reader();
        let rows = rows_of::<K>(id, &lines, reader.as_mut());
        let scan = rows.iter().take_while(|r| r.seq < start).count();
        let items = history_items_of(&transcript, 0, &as_rows(&rows), scan, rows.len() - scan);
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
pub(crate) struct Tail<K: Foreign> {
    id: String,
    path: PathBuf,
    pos: u64,
    reader: Box<dyn Reader>,
    context: Vec<Owned>,
    _kind: PhantomData<K>,
}

impl<K: Foreign> Tail<K> {
    pub(crate) fn open(path: &Path, id: &str, since: Option<u64>) -> Result<Tail<K>, String> {
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        let since = since.unwrap_or(len).min(len);
        let (lines, pos) = lines_in(path, since.saturating_sub(STATE_PAD), since)?;
        let mut reader = K::reader();
        let mut context = rows_of::<K>(id, &lines, reader.as_mut());
        let keep = context.len().saturating_sub(TAIL_CONTEXT);
        context.drain(..keep);
        Ok(Tail {
            id: id.to_string(),
            path: path.to_path_buf(),
            pos: if lines.is_empty() { since } else { pos },
            reader,
            context,
            _kind: PhantomData,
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
        let fresh = rows_of::<K>(&self.id, &lines, self.reader.as_mut());
        let scan = self.context.len();
        let mut all = std::mem::take(&mut self.context);
        all.extend(fresh);
        let items = history_items_of(
            &format!("{}{}", K::PREFIX, self.id),
            0,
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

fn events_route<K: Foreign>(stream: &mut TcpStream, path: &Path, id: &str, path_and_query: &str) {
    let since = match query_param(path_and_query, "since") {
        None => None,
        Some(raw) => match raw.parse::<u64>() {
            Ok(n) => Some(n),
            Err(_) => {
                return super::api_error(
                    stream,
                    400,
                    "bad_request",
                    &format!("`since` is a byte offset, not `{raw}`"),
                );
            }
        },
    };
    let mut tail = match Tail::<K>::open(path, id, since) {
        Ok(t) => t,
        Err(why) => return super::api_error(stream, 500, "transcript_unreadable", &why),
    };
    use crate::browser::http::{event, heartbeat};
    if reply::sse_head(stream).is_err() {
        return;
    }
    let mut live = K::live().contains(id);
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
            let now = K::live().contains(id);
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

/// The shared route plumbing: `/v1/<kind>/sessions`, then `/history`, `/events` or the refusal.
/// `locate` maps the id to the file this kind reads; `list` answers the collection.
pub(crate) fn route_sessions<K: Foreign, L, F>(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
    path_and_query: &str,
    base: &str,
    locate_f: L,
    list_f: F,
) -> bool
where
    L: FnOnce(&str) -> Result<PathBuf, Refusal>,
    F: FnOnce() -> Result<Value, Refusal>,
{
    let Some(rest) = path.strip_prefix(base) else {
        return false;
    };
    if method != "GET" {
        super::openai_error(stream, 405, "wrong method");
        return true;
    }
    if rest.is_empty() {
        match list_f() {
            Ok(v) => reply::json(stream, 200, None, &v),
            Err((status, code, why)) => super::api_error(stream, status, code, &why),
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
    let path = match locate_f(id) {
        Ok(path) => path,
        Err((status, code, why)) => {
            super::api_error(stream, status, code, &why);
            return true;
        }
    };
    match tail.as_str() {
        "/history" => match history_route::<K>(&path, id, path_and_query) {
            Ok(page) => reply::json(stream, 200, None, &page),
            Err((status, code, why)) => super::api_error(stream, status, code, &why),
        },
        "/events" => events_route::<K>(stream, &path, id, path_and_query),
        _ => super::api_error(stream, 404, "no_route", &format!("no route {base}/{rest}")),
    }
    true
}
