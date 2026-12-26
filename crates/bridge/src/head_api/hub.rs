//! P27 slice 1: this head-api as the fleet's hub. Each box in `head-api-boxes.toml` runs its own
//! head-api on loopback, reached over an ssh forward the hub dials. The hub merges the list routes
//! and proxies every request that names one remote session, byte for byte, SSE included.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Server, api_error, decode_segment, query_param, read_secret_file, require_owner};

/// The hub's box list: `~/.config/letibot/head-api-boxes.toml`. Not `hosts.toml`, because old
/// daemons refuse unknown keys there.
pub const BOXES_FILE: &str = "head-api-boxes.toml";

/// How long one box may take to answer a list route before its last good list stands in.
pub const LIST_BUDGET: Duration = Duration::from_millis(1500);

/// How long a proxied request waits for the box's forward to accept.
const CONNECT_PATIENCE: Duration = Duration::from_secs(3);

/// The largest list answer read from a box.
const LIST_MAX: usize = 32 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default, rename = "box")]
    boxes: std::collections::BTreeMap<String, RawBox>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBox {
    url: String,
    token_file: String,
}

/// One box the hub reaches: its head-api's forwarded address and the link token's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoxDef {
    pub name: String,
    /// `host:port` as written, resolved on each connect.
    pub addr: String,
    pub token_file: PathBuf,
}

/// The parsed box list. `home` expands a leading `~/` in `token_file`.
pub fn parse(text: &str, home: &str) -> Result<Vec<BoxDef>, String> {
    let raw: RawFile = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (name, b) in raw.boxes {
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(format!(
                "box name {name:?}: letters, digits, `-`, `_` or `.`"
            ));
        }
        let addr = b
            .url
            .trim()
            .strip_prefix("http://")
            .map(|r| r.trim_end_matches('/'))
            .filter(|r| !r.is_empty() && !r.contains('/') && r.contains(':'))
            .ok_or_else(|| {
                format!(
                    "box `{name}`: url {:?} is `http://HOST:PORT`, the forward's local end",
                    b.url
                )
            })?
            .to_string();
        let token_file = PathBuf::from(super::projects::expand(&b.token_file, home));
        if !token_file.is_absolute() {
            return Err(format!(
                "box `{name}`: token_file {:?} is an absolute path or `~/…`",
                b.token_file
            ));
        }
        out.push(BoxDef {
            name,
            addr,
            token_file,
        });
    }
    Ok(out)
}

/// The box list this head-api reads by default.
pub fn default_file() -> Option<PathBuf> {
    letibot_paths::config_dir().map(|d| d.join(BOXES_FILE))
}

/// `Ok(None)` for a missing file: no boxes, and every route answers as it always did.
pub fn load(path: &Path, home: &str) -> Result<Option<Hub>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let boxes = parse(&text, home).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((!boxes.is_empty()).then(|| Hub::new(boxes)))
}

/// The boxes and what the hub last heard from each.
pub struct Hub {
    boxes: Vec<BoxDef>,
    /// Last good list body per (box, path and query): served, marked, while the box is down.
    last: Mutex<HashMap<(String, String), Value>>,
    /// Session id and model id to the box that listed it.
    index: Mutex<HashMap<String, String>>,
}

impl Hub {
    pub fn new(boxes: Vec<BoxDef>) -> Hub {
        Hub {
            boxes,
            last: Mutex::new(HashMap::new()),
            index: Mutex::new(HashMap::new()),
        }
    }

    pub fn names(&self) -> Vec<String> {
        self.boxes.iter().map(|b| b.name.clone()).collect()
    }

    fn def(&self, name: &str) -> Option<&BoxDef> {
        self.boxes.iter().find(|b| b.name == name)
    }

    /// Take what a box listed as its own. A word this box holds is not that box's, whatever its
    /// list says: the claim is ignored and said. And the first box to list a word keeps it - a
    /// later list naming the same word changes nothing, so nothing ever follows a second claim
    /// to another box. What this box holds is read once, outside the index lock.
    fn learn(&self, server: &Server, boxname: &str, ids: impl IntoIterator<Item = String>) {
        let ids: Vec<String> = ids.into_iter().filter(|id| !id.is_empty()).collect();
        if ids.is_empty() {
            return;
        }
        let held = held_ids(server);
        let mut g = self.index.lock().unwrap_or_else(|e| e.into_inner());
        for id in ids {
            let bare = id.rsplit_once('@').map_or(id.as_str(), |(n, _)| n);
            if held.contains(&id) || held.contains(bare) {
                eprintln!(
                    "head-api: box `{boxname}` listed `{id}`, which this box holds - ignored"
                );
                continue;
            }
            if let Some(first) = g.get(&id)
                && first != boxname
            {
                eprintln!(
                    "head-api: box `{boxname}` listed `{id}`, which box `{first}` listed first - \
                     the first claim stands"
                );
                continue;
            }
            g.insert(id, boxname.to_string());
        }
    }

    fn indexed(&self, id: &str) -> Option<String> {
        self.index
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
}

/// Does this box hold `word` itself: a session of its own by id, model id or short id? A title is
/// not an id - a box anywhere may give a session the same title - so a word is this box's session
/// only when it spells that session's own names.
fn held_here(server: &Server, word: &str) -> bool {
    let word = decode_segment(word);
    if super::store_row(server, &word).is_some() {
        return true;
    }
    let Ok(Some(row)) = super::resolve_exposed(server, &word) else {
        return false;
    };
    let bare = word.rsplit_once('@').map_or(word.as_str(), |(n, _)| n);
    word == row.model_id
        || bare == row.session_id
        || bare == letibot_sessionlog::registry::short_id(&row.session_id)
}

/// Every id this box's own sessions answer to, for a list's worth of claims in one read: a
/// session id in the store, its short form, and the model id `GET /v1/models` spells for it.
fn held_ids(server: &Server) -> std::collections::HashSet<String> {
    let mut out = std::collections::HashSet::new();
    if let Ok(rows) = super::exposed(&server.store, &server.rundir, &server.host) {
        for r in rows {
            out.insert(letibot_sessionlog::registry::short_id(&r.session_id));
            out.insert(r.session_id);
            out.insert(r.model_id);
        }
    }
    if crate::store::exists(&server.store)
        && let Ok(store) = crate::store::open_read(&server.store, "session", None)
        && let Ok(rows) = store.list_sessions()
    {
        for s in rows {
            out.insert(letibot_sessionlog::registry::short_id(&s.id));
            out.insert(s.id);
        }
    }
    out
}

/// What one box answered a list route with, or the stand-in when it did not.
struct Listed {
    boxname: String,
    body: Value,
    reachable: bool,
}

/// Every box's answer to `GET path_and_query`, in parallel, each within [`LIST_BUDGET`]. A box
/// that does not answer 200 gives its last good body, or nothing when there is none.
fn fan_out(hub: &Hub, path_and_query: &str) -> Vec<Listed> {
    let answers: Vec<(String, Option<Value>)> = std::thread::scope(|s| {
        let handles: Vec<_> = hub
            .boxes
            .iter()
            .map(|b| {
                s.spawn(move || {
                    let got = get_json(b, path_and_query, LIST_BUDGET);
                    (b.name.clone(), got.ok())
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    let mut last = hub.last.lock().unwrap_or_else(|e| e.into_inner());
    answers
        .into_iter()
        .filter_map(|(boxname, got)| {
            let key = (boxname.clone(), path_and_query.to_string());
            match got {
                Some(body) => {
                    last.insert(key, body.clone());
                    Some(Listed {
                        boxname,
                        body,
                        reachable: true,
                    })
                }
                None => last.get(&key).cloned().map(|body| Listed {
                    boxname,
                    body,
                    reachable: false,
                }),
            }
        })
        .collect()
}

/// A down box's row: still listed, so a stored chat is never refused for a vanished model id,
/// but stopped and marked.
fn mark_unreachable(row: &mut Value) {
    row["state"] = json!("stopped");
    row["reachable"] = json!(false);
    if row.get("live").is_some() {
        row["live"] = json!(false);
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `GET /v1/models`: this box's rows and, for an owner, every box's, each with an additive `box`.
/// A non-owner sees this box's rows only, so its listing never fans out.
pub fn models_route(stream: &mut TcpStream, server: &Server, hub: &Hub, label: &str, owner: bool) {
    let local = match super::box_models_json(server) {
        Ok(v) => v,
        Err(why) => return super::openai_error(stream, 500, &why),
    };
    let mut data: Vec<Value> = local["data"].as_array().cloned().unwrap_or_default();
    for row in &mut data {
        row["box"] = json!(server.host);
    }
    let listed = if owner {
        fan_out(hub, super::PATH_MODELS)
    } else {
        Vec::new()
    };
    for listed in listed {
        let rows = listed.body["data"].as_array().cloned().unwrap_or_default();
        hub.learn(
            server,
            &listed.boxname,
            rows.iter()
                .flat_map(|r| [str_of(r, "id"), str_of(r, "session_id")])
                .flatten()
                .map(str::to_string),
        );
        for mut row in rows {
            row["box"] = json!(listed.boxname);
            if !listed.reachable {
                mark_unreachable(&mut row);
            }
            data.push(row);
        }
    }
    data.sort_by_key(|r| std::cmp::Reverse(r["created"].as_i64().unwrap_or(0)));
    let mut body = json!({ "object": "list", "data": data });
    super::keep_reachable(server, label, owner, &mut body);
    super::reply::json(stream, 200, None, &body);
}

/// `GET /v1/sessions`: the panel of every box, newest activity first, each row with a `box`.
pub fn sessions_route(stream: &mut TcpStream, server: &Server, hub: &Hub, path_and_query: &str) {
    let local = match super::sessions_list_json(server, path_and_query) {
        Ok(v) => v,
        Err((status, code, why)) => return api_error(stream, status, code, &why),
    };
    let mut rows: Vec<Value> = local["sessions"].as_array().cloned().unwrap_or_default();
    for row in &mut rows {
        row["box"] = json!(server.host);
    }
    for listed in fan_out(hub, path_and_query) {
        let theirs = listed.body["sessions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        hub.learn(
            server,
            &listed.boxname,
            theirs
                .iter()
                .flat_map(|r| [str_of(r, "id"), str_of(r, "model_id")])
                .flatten()
                .map(str::to_string),
        );
        for mut row in theirs {
            row["box"] = json!(listed.boxname);
            if !listed.reachable {
                mark_unreachable(&mut row);
            }
            rows.push(row);
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r["last_activity_ms"].as_i64().unwrap_or(0)));
    super::reply::json(stream, 200, None, &json!({ "sessions": rows }));
}

/// The box a session word names, when it is not this one: a `@box` suffix, then the index.
/// This box's own record comes first, always: a session it holds is answered here whatever a
/// box's list says about it, and a name it holds is its own. A miss that this box cannot answer
/// either asks every box once and looks again.
pub fn box_of(server: &Server, hub: &Hub, word: &str) -> Option<String> {
    let word = decode_segment(word);
    if super::store_row(server, &word).is_some()
        || matches!(super::resolve_exposed(server, &word), Ok(Some(_)))
    {
        return None;
    }
    if let Some((_, b)) = word.rsplit_once('@') {
        if b == server.host {
            return None;
        }
        if hub.def(b).is_some() {
            return Some(b.to_string());
        }
    }
    if let Some(b) = hub.indexed(&word) {
        return Some(b);
    }
    for listed in fan_out(hub, super::PATH_MODELS) {
        if !listed.reachable {
            continue;
        }
        let rows = listed.body["data"].as_array().cloned().unwrap_or_default();
        hub.learn(
            server,
            &listed.boxname,
            rows.iter()
                .flat_map(|r| [str_of(r, "id"), str_of(r, "session_id")])
                .flatten()
                .map(str::to_string),
        );
    }
    hub.indexed(&word)
}

/// [`box_of`] without the fan-out on a miss: this box's own record first, then a `@box` suffix,
/// then a word the index already holds.
fn known_box(server: &Server, hub: &Hub, word: &str) -> Option<String> {
    let word = decode_segment(word);
    if super::store_row(server, &word).is_some()
        || matches!(super::resolve_exposed(server, &word), Ok(Some(_)))
    {
        return None;
    }
    if let Some((_, b)) = word.rsplit_once('@') {
        if b == server.host {
            return None;
        }
        if hub.def(b).is_some() {
            return Some(b.to_string());
        }
    }
    hub.indexed(&word)
}

/// Why a secret card for `word` does not go to `boxname`, the box [`box_of`] named: a secret
/// value follows a session to one box only - the one that owns it by this box's own record, which
/// is this box and so no box at all, or by the first box that listed it. A `@box` suffix naming
/// another box is not obeyed for it.
fn secret_refusal(server: &Server, hub: &Hub, word: &str, boxname: &str) -> Option<String> {
    let bare = word.rsplit_once('@').map_or(word, |(n, _)| n);
    if held_here(server, word) || held_here(server, bare) {
        return Some(format!(
            "`{word}` is a session of this box, so its secret card is answered here and is sent \
             to no other box (not `{boxname}`)"
        ));
    }
    match hub.indexed(bare) {
        Some(owner) if owner != boxname => Some(format!(
            "`{bare}` is a session of box `{owner}`, the first box that listed it, so its secret \
             card is not sent to `{boxname}`"
        )),
        _ => None,
    }
}

/// The session word a request addresses, if it addresses one: a `/v1/sessions/<word>/…` path,
/// `?model=` on the card list, or `model` in the body of a completion or a card answer.
fn addressed_word(req: &crate::browser::http::Request, path: &str) -> Option<String> {
    if let Some(rest) = path.strip_prefix("/v1/sessions/") {
        let (word, tail) = rest.split_once('/')?;
        return (!word.is_empty() && !tail.is_empty()).then(|| word.to_string());
    }
    match (req.method.as_str(), path) {
        ("GET", super::PATH_CARDS) => query_param(&req.path, "model"),
        ("POST", super::PATH_CHAT | super::PATH_CARDS_ANSWER | super::PATH_CARDS_SECRET) => {
            serde_json::from_slice::<Value>(&req.body)
                .ok()?
                .get("model")
                .and_then(Value::as_str)
                .map(|m| m.trim().to_string())
        }
        _ => None,
    }
}

/// Route a request through the hub when it is the hub's to answer: a merged list, or one that
/// names a remote box's session. `false` leaves it to this box's own routes.
pub fn route(
    stream: &mut TcpStream,
    server: &Server,
    hub: &Hub,
    req: &crate::browser::http::Request,
    path: &str,
    label: &str,
    owner: bool,
) -> bool {
    match (req.method.as_str(), path) {
        ("GET", super::PATH_MODELS) => {
            models_route(stream, server, hub, label, owner);
            return true;
        }
        ("GET", super::PATH_SESSIONS) => {
            if require_owner(stream, owner) {
                sessions_route(stream, server, hub, &req.path);
            }
            return true;
        }
        _ => {}
    }
    let Some(word) = addressed_word(req, path) else {
        return false;
    };
    // A non-owner never makes the hub ask every box: only a word it already knows is proxied.
    let found = if owner {
        box_of(server, hub, &word)
    } else {
        known_box(server, hub, &word)
    };
    let Some(boxname) = found else {
        return false;
    };
    // The forward goes out with the hub's link token, an owner line on that box, and nothing in it
    // says who asked yet (slice 2). So only an owner gets anything proxied. The Stop button is the
    // one route the box itself answers to any token that may chat.
    if !is_stop(req, path) && !require_owner(stream, owner) {
        return true;
    }
    // A secret card goes only to the box that owns the session, and only for an owner.
    if path == super::PATH_CARDS_SECRET
        && let Some(why) = secret_refusal(server, hub, &word, &boxname)
    {
        api_error(stream, 404, "no_session", &why);
        return true;
    }
    // The link token reaches every session on that box, so the share is checked here.
    if !server.reaches(label, owner, &[&word]) {
        super::openai_error(stream, 404, &super::no_session_said(&word));
        return true;
    }
    match hub.def(&boxname) {
        Some(def) => proxy(stream, def, req),
        None => return false,
    }
    true
}

/// `POST /v1/sessions/{model}/interrupt` with `{model}` one segment. The exemption must not lean
/// on the remote box checking the method and shape before its own owner gate.
fn is_stop(req: &crate::browser::http::Request, path: &str) -> bool {
    let raw = path
        .strip_prefix("/v1/sessions/")
        .and_then(|r| r.strip_suffix("/interrupt"));
    req.method == "POST"
        && raw.is_some_and(|w| !w.is_empty() && !w.contains('/'))
        && super::interrupt_target(path).is_some_and(|m| !m.contains('/'))
}

/// Headers the hub sets itself or that belong to one hop.
fn hop_header(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "authorization"
            | "connection"
            | "content-length"
            | "transfer-encoding"
            | "keep-alive"
            | "proxy-connection"
            | "te"
            | "upgrade"
    )
}

fn request_head(
    def: &BoxDef,
    method: &str,
    path: &str,
    token: &str,
    extra: &str,
    len: usize,
) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n{extra}Content-Length: {len}\r\n\r\n",
        def.addr
    )
}

fn connect(def: &BoxDef, patience: Duration) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = def
        .addr
        .to_socket_addrs()
        .map_err(|e| format!("{}: {e}", def.addr))?
        .collect();
    let mut last = format!("{}: no address", def.addr);
    for a in addrs {
        match TcpStream::connect_timeout(&a, patience) {
            Ok(s) => return Ok(s),
            Err(e) => last = format!("{a}: {e}"),
        }
    }
    Err(last)
}

fn unreachable(stream: &mut TcpStream, def: &BoxDef, why: &str) {
    api_error(
        stream,
        503,
        "box_unreachable",
        &format!(
            "box `{}` is unreachable ({why}); a prompt is not retried, send it again when the \
             box is back",
            def.name
        ),
    );
}

/// Forward one request to `def` and copy its answer back unchanged until the box closes. Never
/// retried: a prompt is not idempotent. The body is neither logged nor kept.
fn proxy(stream: &mut TcpStream, def: &BoxDef, req: &crate::browser::http::Request) {
    let token = match read_secret_file(&def.token_file, "box link token") {
        Ok(t) => t,
        Err(why) => {
            return api_error(
                stream,
                503,
                "box_unlinked",
                &format!("box `{}` has no usable link token: {why}", def.name),
            );
        }
    };
    let mut up = match connect(def, CONNECT_PATIENCE) {
        Ok(s) => s,
        Err(why) => return unreachable(stream, def, &why),
    };
    let extra: String = req
        .headers
        .iter()
        .filter(|(n, _)| !hop_header(n))
        .map(|(n, v)| format!("{n}: {v}\r\n"))
        .collect();
    let head = request_head(def, &req.method, &req.path, &token, &extra, req.body.len());
    if let Err(e) = up
        .write_all(head.as_bytes())
        .and_then(|()| up.write_all(&req.body))
        .and_then(|()| up.flush())
    {
        return unreachable(stream, def, &e.to_string());
    }
    let mut buf = [0u8; 16 * 1024];
    let mut wrote = false;
    loop {
        match up.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = stream.flush();
                wrote = true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if !wrote {
                    unreachable(stream, def, &e.to_string());
                }
                break;
            }
        }
    }
    if !wrote {
        unreachable(stream, def, "the box closed without an answer");
    }
}

/// `GET path` on one box, as JSON, within `budget`. Any status but 200 is an error.
fn get_json(def: &BoxDef, path: &str, budget: Duration) -> Result<Value, String> {
    let deadline = Instant::now() + budget;
    let token = read_secret_file(&def.token_file, "box link token")?;
    let mut s = connect(def, budget)?;
    let head = request_head(def, "GET", path, &token, "", 0);
    let left = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    s.set_write_timeout(Some(left)).map_err(|e| e.to_string())?;
    s.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("no answer within {} ms", budget.as_millis()));
        }
        s.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > LIST_MAX {
                    return Err("the answer is too large".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("no HTTP head")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or("no status")?;
    if status != 200 {
        return Err(format!("status {status}"));
    }
    serde_json::from_slice(&raw[split + 4..]).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_box_list_parses_and_refuses_what_it_cannot_dial() {
        let boxes = parse(
            "[box.arangodb1]\nurl = \"http://127.0.0.1:18801\"\ntoken_file = \"~/.config/letibot/hub-links/arangodb1.token\"\n",
            "/home/u",
        )
        .unwrap();
        assert_eq!(
            boxes,
            vec![BoxDef {
                name: "arangodb1".into(),
                addr: "127.0.0.1:18801".into(),
                token_file: "/home/u/.config/letibot/hub-links/arangodb1.token".into(),
            }]
        );
        for bad in [
            "[box.a]\nurl = \"https://127.0.0.1:1\"\ntoken_file = \"/t\"\n",
            "[box.a]\nurl = \"http://127.0.0.1:1/v1\"\ntoken_file = \"/t\"\n",
            "[box.a]\nurl = \"http://127.0.0.1:1\"\ntoken_file = \"rel\"\n",
            "[box.a]\nurl = \"http://127.0.0.1:1\"\ntoken_file = \"/t\"\ntoken = \"x\"\n",
            "[box.\"a/b\"]\nurl = \"http://127.0.0.1:1\"\ntoken_file = \"/t\"\n",
        ] {
            assert!(parse(bad, "/home/u").is_err(), "{bad}");
        }
    }

    #[test]
    fn a_missing_box_list_is_no_hub() {
        let p = std::env::temp_dir().join(format!("no-boxes-{}.toml", std::process::id()));
        assert!(load(&p, "/home/u").unwrap().is_none());
    }

    #[test]
    fn a_down_row_is_stopped_and_unreachable() {
        let mut row = json!({"id": "x@b", "state": "running", "live": true});
        mark_unreachable(&mut row);
        assert_eq!(
            row,
            json!({"id": "x@b", "state": "stopped", "live": false, "reachable": false})
        );
    }
}
