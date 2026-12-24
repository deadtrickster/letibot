//! The selection a session's heads share (S13): `GET`/`PUT`/`DELETE
//! /v1/sessions/{model}/selection`, owner-only like every route under `/v1/sessions/`.
//!
//! The daemon keeps one selection per session beside the session (`session_selection`), so the
//! TUI and a chat read and write the same thing. Its body is letichat's `TSelection` plus the
//! TUI's `attached`: `{v, rev, entries, attached}`. A container is the TUI's `{message: <item id>,
//! part: 0, block: <diagram fence index>}`; head-api adds `fence`, the digest of that diagram's
//! source, so a chat can find the same diagram among its own messages. A chat writes a container
//! as `{fence}` alone and head-api resolves it to the newest item drawing that source.
//!
//! `rev` is optimistic: a `PUT` or `DELETE` naming a rev the daemon has moved past is `409
//! {"error":"stale_rev", ...what is stored}`. A `PUT` without `attached` keeps the stored flag. A
//! daemon below `SELECTION_SINCE` is `501 {"error":"selection_unsupported"}`. Every write that
//! lands reaches the session's other heads at once, and a chat through the notify push:
//! `{"type":"selection", label, session_id, model_id, title, aliases, rev, by}`.

use sha2::{Digest, Sha256};

use super::*;
use letibot_sessionlog::protocol::SELECTION_SINCE;

pub const SESSION_SELECTION_TAIL: &str = "selection";

/// letichat's `SELECTION_LIMITS`: what one stored selection may hold.
pub const MAX_ENTRIES: usize = 200;
pub const MAX_BYTES: usize = 64 * 1024;

/// How many of the newest assistant rows with a fence are read to find a diagram by digest.
const FENCE_ROWS: u32 = 400;

/// How long a route waits for the daemon's `Selection`.
const PATIENCE: Duration = Duration::from_secs(10);

/// A write racing another head's retries this often before it says so.
const WRITE_TRIES: usize = 3;

/// One diagram fence of one assistant row: the TUI's container for it and its source digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceAt {
    pub item_id: String,
    pub block: u32,
    pub sha: String,
}

/// sha256 hex of a diagram's source, trimmed: the key a chat and the TUI find one diagram by.
pub fn fence_digest(source: &str) -> String {
    let mut h = Sha256::new();
    h.update(source.trim().as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn diagram_word(info: &str) -> bool {
    let w = info.split_whitespace().next().unwrap_or("");
    ["mermaid", "drawio", "draw.io"]
        .iter()
        .any(|k| w.eq_ignore_ascii_case(k))
}

/// The closed diagram fences of `text`, in order, as `(block, source)`. `block` counts mermaid and
/// draw.io fences alike, which is the TUI's card index and letichat's `mermaid-<n>`.
pub fn diagram_fences(text: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut open: Option<(char, usize, bool, Vec<&str>)> = None;
    for line in text.split('\n') {
        let t = line.trim();
        if let Some((ch, n, diagram, body)) = &mut open {
            let run = t.chars().take_while(|c| c == ch).count();
            if run >= *n && run == t.chars().count() {
                if *diagram {
                    out.push((out.len() as u32, body.join("\n")));
                }
                open = None;
            } else {
                body.push(line);
            }
            continue;
        }
        let Some(ch) = t.chars().next().filter(|c| *c == '`' || *c == '~') else {
            continue;
        };
        let n = t.chars().take_while(|c| *c == ch).count();
        if n < 3 {
            continue;
        }
        let info = &t[n..];
        if ch == '`' && info.contains('`') {
            continue;
        }
        open = Some((ch, n, diagram_word(info), Vec::new()));
    }
    out
}

/// Every diagram fence of the session's newest assistant rows, newest row first.
fn fences_of(server: &Server, row: &Exposed) -> Result<Vec<FenceAt>, String> {
    let store =
        crate::store::open_read(&server.store, "transcript", Some(Path::new(&row.workspace)))
            .map_err(|e| e.to_string())?;
    let Some(transcript) = store
        .current_transcript_id(&row.session_id)
        .map_err(|e| e.to_string())?
    else {
        return Ok(Vec::new());
    };
    let rows = store
        .fenced_rows(&transcript, "assistant", FENCE_ROWS)
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (item_id, json) in rows {
        let Ok(TranscriptItem::Assistant { text, .. }) = serde_json::from_str(&json) else {
            continue;
        };
        for (block, source) in diagram_fences(&text) {
            out.push(FenceAt {
                item_id: item_id.clone(),
                block,
                sha: fence_digest(&source),
            });
        }
    }
    Ok(out)
}

/// The containers of `entries`, mutably.
fn containers(sel: &mut Value) -> impl Iterator<Item = &mut serde_json::Map<String, Value>> {
    sel.get_mut("entries")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(|e| e.pointer_mut("/ref/container"))
        .filter_map(Value::as_object_mut)
}

/// Add `fence` to every container naming a diagram the transcript still draws.
pub fn annotate(sel: &mut Value, fences: &[FenceAt]) {
    for c in containers(sel) {
        let (Some(item), Some(block)) = (
            c.get("message").and_then(Value::as_str),
            c.get("block").and_then(Value::as_u64),
        ) else {
            continue;
        };
        if let Some(f) = fences
            .iter()
            .find(|f| f.item_id == item && u64::from(f.block) == block)
        {
            c.insert("fence".into(), json!(f.sha));
        }
    }
}

/// Turn every `{fence}` container into the TUI's, by the newest row drawing that source, and drop
/// `fence` from the rest. `Err` names a digest no row draws.
pub fn resolve(sel: &mut Value, fences: &[FenceAt]) -> Result<(), String> {
    for c in containers(sel) {
        let Some(sha) = c.remove("fence") else {
            continue;
        };
        if c.contains_key("message") {
            continue;
        }
        let sha = sha.as_str().unwrap_or_default().to_string();
        let Some(f) = fences.iter().find(|f| f.sha == sha) else {
            return Err(sha);
        };
        c.insert("message".into(), json!(f.item_id));
        c.insert("part".into(), json!(0));
        c.insert("block".into(), json!(f.block));
    }
    Ok(())
}

/// The selection a stored row holds, with the daemon's rev: an empty one when nothing is stored.
pub fn stored_body(json: Option<&str>, rev: u64) -> Value {
    let mut v = json
        .and_then(|j| serde_json::from_str::<Value>(j).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "entries": [], "attached": false }));
    v["v"] = json!(1);
    v["rev"] = json!(rev);
    if !v["entries"].is_array() {
        v["entries"] = json!([]);
    }
    if !v["attached"].is_boolean() {
        v["attached"] = json!(false);
    }
    v
}

/// What a write asks for: its entries, `attached` when it names one, and the rev it read.
#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    pub entries: Vec<Value>,
    pub attached: Option<bool>,
    pub rev: Option<u64>,
}

/// Read a `PUT` body; `Err` is `(status, sentence)`.
pub fn parse_write(body: &[u8]) -> Result<Write, (u16, String)> {
    let bad = |why: &str| (400, format!("bad_selection: {why}"));
    let v: Value = serde_json::from_slice(body).map_err(|e| bad(&e.to_string()))?;
    let Some(o) = v.as_object() else {
        return Err(bad("the body is not an object"));
    };
    let entries = match o.get("entries") {
        Some(Value::Array(a)) => a.clone(),
        _ => return Err(bad("`entries` is not a list")),
    };
    if entries.len() > MAX_ENTRIES {
        return Err((
            413,
            format!("selection_too_large: over {MAX_ENTRIES} entries"),
        ));
    }
    for (i, e) in entries.iter().enumerate() {
        let ok = e.pointer("/ref/container").is_some_and(Value::is_object)
            && e.pointer("/ref/path").is_some_and(Value::is_string)
            && e.pointer("/ref/type").is_some_and(Value::is_string)
            && e.get("kind").is_some_and(Value::is_string)
            && e.get("label").is_some_and(Value::is_string);
        if !ok {
            return Err(bad(&format!(
                "entry {i} needs ref.type, ref.container, ref.path, kind and label"
            )));
        }
    }
    let attached = match o.get("attached") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(bad("`attached` is not a boolean")),
    };
    let rev = match o.get("rev") {
        None | Some(Value::Null) => None,
        Some(r) => Some(r.as_u64().ok_or_else(|| bad("`rev` is not a count"))?),
    };
    Ok(Write {
        entries,
        attached,
        rev,
    })
}

/// The JSON the daemon stores for a write over `current`: `attached` kept when the write names
/// none, and off when nothing live is left.
pub fn compose(current: &Value, w: &Write) -> Value {
    let attached = w
        .attached
        .unwrap_or_else(|| current["attached"].as_bool().unwrap_or(false));
    let live = w
        .entries
        .iter()
        .any(|e| !e["stale"].as_bool().unwrap_or(false));
    json!({ "v": 1, "entries": w.entries, "attached": attached && live })
}

fn error_body(code: &str, extra: Value) -> Value {
    let mut v = json!({ "error": code });
    if let (Some(o), Some(x)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in x {
            o.insert(k.clone(), val.clone());
        }
    }
    v
}

/// The daemon's `Selection`, read off this head's feed: `(rev, json, stale)`.
fn answer(live: &mut Live, mine: Option<&str>) -> Result<(u64, Option<String>, bool), String> {
    match wait_frame(live, PATIENCE, |f| match f {
        ServerFrame::Selection {
            client_request_id, ..
        } => client_request_id.as_deref() == mine,
        _ => false,
    }) {
        Waited::Frame(f) => match *f {
            ServerFrame::Selection {
                rev,
                selection,
                stale,
                ..
            } => Ok((rev, selection, stale)),
            other => Err(format!("the daemon answered {other:?}, not a selection")),
        },
        Waited::Byed(why) => Err(format!("the daemon closed the read: {why}")),
        Waited::TimedOut => Err(format!(
            "the daemon did not answer within {PATIENCE:?}; nothing was invented"
        )),
    }
}

fn read(live: &mut Live) -> Result<(u64, Option<String>), String> {
    live.client
        .get_selection()
        .map_err(|e| format!("could not ask for the selection: {e}"))?;
    answer(live, None).map(|(rev, json, _)| (rev, json))
}

fn write(
    live: &mut Live,
    base: Option<u64>,
    json: Option<String>,
) -> Result<(u64, Option<String>, bool), String> {
    let mine = live
        .client
        .set_selection(None, base, json)
        .map_err(|e| format!("could not send the selection: {e}"))?
        .ok_or("the daemon does not keep selections")?;
    answer(live, Some(&mine))
}

/// `GET`, `PUT` or `DELETE /v1/sessions/{model}/selection`.
pub(super) fn selection_route(
    stream: &mut TcpStream,
    server: &Server,
    label: &str,
    model: &str,
    method: &str,
    path_and_query: &str,
    body: &[u8],
) {
    let row = match addressed(server, model) {
        Ok(r) => r,
        Err((status, why)) => return openai_error(stream, status, &why),
    };
    let parsed = match method {
        "PUT" => match parse_write(body) {
            Ok(w) => Some(w),
            Err((status, why)) => {
                let (code, _) = why.split_once(':').unwrap_or((&why, ""));
                return reply::json(
                    stream,
                    status,
                    None,
                    &error_body(code, json!({ "message": why })),
                );
            }
        },
        _ => None,
    };
    let mut live = match attach_live(&row.socket, &row.session_id, &head_identity(label)) {
        Ok(l) => l,
        Err(why) => return openai_error(stream, 502, &why),
    };
    if live.proto < SELECTION_SINCE {
        return reply::json(
            stream,
            501,
            None,
            &error_body(
                "selection_unsupported",
                json!({ "message": format!(
                    "the daemon holding this session speaks protocol {}, below {SELECTION_SINCE}, \
                     and keeps no selection; restart it to share one",
                    live.proto
                ) }),
            ),
        );
    }
    let fences = || fences_of(server, &row).unwrap_or_default();
    let done =
        |stream: &mut TcpStream, status: u16, rev: u64, json: Option<&str>, err: Option<&str>| {
            let mut body = stored_body(json, rev);
            annotate(&mut body, &fences());
            if let Some(code) = err {
                body = error_body(code, body);
            }
            reply::json(stream, status, None, &body);
        };
    let outcome: Result<Outcome, Refused> = match (method, parsed) {
        ("GET", _) => read(&mut live)
            .map(|(rev, json)| (200, rev, json, None))
            .map_err(Refused::Daemon),
        ("DELETE", _) => {
            let base = query_param(path_and_query, "rev").and_then(|r| r.parse::<u64>().ok());
            write(&mut live, base, None)
                .map(|(rev, json, stale)| {
                    if stale {
                        (409, rev, json, Some("stale_rev"))
                    } else {
                        (200, rev, json, None)
                    }
                })
                .map_err(Refused::Daemon)
        }
        ("PUT", Some(mut w)) => {
            let mut sel = json!({ "entries": std::mem::take(&mut w.entries) });
            if let Err(sha) = resolve(&mut sel, &fences()) {
                return reply::json(
                    stream,
                    422,
                    None,
                    &error_body("unknown_fence", json!({ "fence": sha })),
                );
            }
            w.entries = sel["entries"].as_array().cloned().unwrap_or_default();
            put(&mut live, &w)
        }
        _ => return openai_error(stream, 405, "wrong method"),
    };
    live.detach();
    match outcome {
        Ok((status, rev, json, err)) => done(stream, status, rev, json.as_deref(), err),
        Err(Refused::TooLarge) => reply::json(
            stream,
            413,
            None,
            &error_body(
                "selection_too_large",
                json!({ "message": format!("a selection is at most {MAX_BYTES} bytes") }),
            ),
        ),
        Err(Refused::Daemon(why)) => openai_error(stream, 502, &why),
    }
}

enum Refused {
    TooLarge,
    Daemon(String),
}

impl From<String> for Refused {
    fn from(why: String) -> Self {
        Refused::Daemon(why)
    }
}

type Outcome = (u16, u64, Option<String>, Option<&'static str>);

/// A `PUT`: at the rev it names, or read-then-write at the current one, retried when another head
/// wrote in between.
fn put(live: &mut Live, w: &Write) -> Result<Outcome, Refused> {
    for _ in 0..WRITE_TRIES {
        let (rev, json) = read(live)?;
        if w.rev.is_some_and(|r| r != rev) {
            return Ok((409, rev, json, Some("stale_rev")));
        }
        let next = serde_json::to_string(&compose(&stored_body(json.as_deref(), rev), w))
            .map_err(|e| Refused::Daemon(e.to_string()))?;
        if next.len() > MAX_BYTES {
            return Err(Refused::TooLarge);
        }
        let (rev, json, stale) = write(live, Some(rev), Some(next))?;
        if !stale {
            return Ok((200, rev, json, None));
        }
        if w.rev.is_some() {
            return Ok((409, rev, json, Some("stale_rev")));
        }
    }
    Err(Refused::Daemon(format!(
        "other heads wrote the selection {WRITE_TRIES} times while this write was being made"
    )))
}

impl Server {
    /// The watch saw a selection land: tell each account's chat but the one that wrote it.
    pub(super) fn watch_selection(&self, session: &str, rev: u64, by: &str) {
        let rows = match exposed(&self.store, &self.rundir, &self.host) {
            Ok(r) => r,
            Err(_) => return,
        };
        let Some(row) = rows.into_iter().find(|r| r.session_id == session) else {
            return;
        };
        let title = row
            .model_id
            .rsplit_once('@')
            .map(|(name, _)| name.to_string())
            .unwrap_or_else(|| row.model_id.clone());
        let mut aliases = vec![row.model_id.clone(), row.session_id.clone()];
        if let Some(seen) = self
            .aliases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(session)
        {
            for a in seen {
                if !a.is_empty() && !aliases.contains(a) {
                    aliases.push(a.clone());
                }
            }
        }
        for label in self.labels_for(session) {
            if head_identity(&label) == by {
                continue;
            }
            self.queue(json!({
                "type": "selection",
                "label": label,
                "session_id": row.session_id,
                "model_id": row.model_id,
                "title": title,
                "aliases": aliases,
                "rev": rev,
                "by": by,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPLY: &str = "Here:\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\nand the file\n\n\
                         ~~~drawio\n<mxfile/>\n~~~\n\n```rust\nfn x() {}\n```\n\n````Mermaid title\n\
                         graph TD\n  C\n````\n";

    #[test]
    fn diagram_fences_count_mermaid_and_drawio_alike_and_skip_code() {
        let f = diagram_fences(REPLY);
        assert_eq!(
            f,
            vec![
                (0, "flowchart LR\n  A --> B".to_string()),
                (1, "<mxfile/>".to_string()),
                (2, "graph TD\n  C".to_string()),
            ]
        );
        assert!(diagram_fences("```mermaid\nnever closed").is_empty());
    }

    /// letichat's `selection-fences.json`: both sides must find and digest the same fences.
    #[test]
    fn letichats_fence_vector_digests_the_same() {
        let text = "Intro\n```mermaid\ngraph TD\n  A[Start] --> B{ok?}\n```\nSome code:\n```text\n\
                    ```mermaid\nnot a diagram\n```\n~~~~ Draw.io extra\n\
                    <mxfile><diagram name=\"p1\"/></mxfile>\n~~~~\n```mermaid\n  \nsequenceDiagram\n\
                    \x20 Alice->>Bob: hi\n  \n  ````  \nTail\n```Mermaid\nunclosed\n";
        let got: Vec<(u32, String)> = diagram_fences(text)
            .into_iter()
            .map(|(b, src)| (b, fence_digest(&src)))
            .collect();
        assert_eq!(
            got,
            vec![
                (
                    0,
                    "05b1b0e5b5e5f52842d1de18afd03685b3df8dd232ac4ca0435342b2c77810cd".into()
                ),
                (
                    1,
                    "0ca77742e912f13649d34bdb19739bac8d8f78874762f821e0b7069c6e5cf54e".into()
                ),
                (
                    2,
                    "49ec2c4866e47ee7f46a67cde8466d0eeb03dff467257ea9dc8d0585f6bc5e28".into()
                ),
            ]
        );
    }

    #[test]
    fn the_digest_is_of_the_trimmed_source() {
        assert_eq!(
            fence_digest("flowchart LR\n  A --> B\n"),
            fence_digest("flowchart LR\n  A --> B")
        );
        assert_eq!(
            fence_digest(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    fn fences() -> Vec<FenceAt> {
        vec![
            FenceAt {
                item_id: "it-9".into(),
                block: 1,
                sha: "bbb".into(),
            },
            FenceAt {
                item_id: "it-3".into(),
                block: 0,
                sha: "bbb".into(),
            },
            FenceAt {
                item_id: "it-3".into(),
                block: 1,
                sha: "ccc".into(),
            },
        ]
    }

    fn entry(container: Value) -> Value {
        json!({"ref": {"type": "mermaid", "container": container, "version": 1, "path": "node/A"},
               "kind": "node", "label": "A"})
    }

    #[test]
    fn a_fence_resolves_to_the_newest_row_and_a_message_is_annotated_back() {
        let mut sel = json!({"entries": [
            entry(json!({"fence": "bbb"})),
            entry(json!({"message": "it-3", "part": 0, "block": 1, "fence": "stale-echo"})),
        ]});
        resolve(&mut sel, &fences()).unwrap();
        assert_eq!(
            sel["entries"][0]["ref"]["container"],
            json!({"message": "it-9", "part": 0, "block": 1})
        );
        assert_eq!(
            sel["entries"][1]["ref"]["container"],
            json!({"message": "it-3", "part": 0, "block": 1})
        );
        annotate(&mut sel, &fences());
        assert_eq!(sel["entries"][0]["ref"]["container"]["fence"], "bbb");
        assert_eq!(sel["entries"][1]["ref"]["container"]["fence"], "ccc");
        let mut unknown = json!({"entries": [entry(json!({"fence": "zzz"}))]});
        assert_eq!(resolve(&mut unknown, &fences()), Err("zzz".to_string()));
    }

    #[test]
    fn a_write_keeps_the_stored_attach_unless_it_names_one() {
        let current = stored_body(Some(r#"{"v":1,"entries":[],"attached":true}"#), 4);
        let w = parse_write(br#"{"entries":[{"ref":{"type":"mermaid","container":{"fence":"b"},"version":1,"path":"node/A"},"kind":"node","label":"A"}]}"#).unwrap();
        assert_eq!(w.rev, None);
        assert_eq!(compose(&current, &w)["attached"], true);
        let w = Write {
            attached: Some(false),
            ..w
        };
        assert_eq!(compose(&current, &w)["attached"], false);
        let gone = Write {
            entries: vec![json!({"stale": true})],
            attached: Some(true),
            rev: None,
        };
        assert_eq!(
            compose(&current, &gone)["attached"],
            false,
            "nothing live is nothing to attach"
        );
    }

    #[test]
    fn a_bad_write_is_refused_by_what_is_wrong() {
        assert_eq!(parse_write(b"[]").unwrap_err().0, 400);
        assert_eq!(parse_write(br#"{"entries":[{}]}"#).unwrap_err().0, 400);
        assert_eq!(
            parse_write(br#"{"entries":[],"rev":"x"}"#).unwrap_err().0,
            400
        );
        let many = json!({"entries": vec![entry(json!({"fence": "b"})); MAX_ENTRIES + 1]});
        assert_eq!(parse_write(many.to_string().as_bytes()).unwrap_err().0, 413);
        assert_eq!(
            parse_write(br#"{"entries":[],"rev":3,"attached":true}"#).unwrap(),
            Write {
                entries: vec![],
                attached: Some(true),
                rev: Some(3)
            }
        );
    }

    #[test]
    fn an_empty_store_reads_as_an_empty_selection_at_its_rev() {
        assert_eq!(
            stored_body(None, 7),
            json!({"v": 1, "rev": 7, "entries": [], "attached": false})
        );
    }
}
