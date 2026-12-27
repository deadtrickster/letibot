//! A loopback door that keeps the delta-turn contract (llama.cpp `docs/delta-turns.md`, "Shadow
//! lineage"): each response's conversation under its id, the hash over the bytes that produced
//! it, `409 resend_full` on a miss, and an extension (`max_tokens: 0`, no generation prompt)
//! answered with an id, `delta_state` and no tokens. An id is kept only once its final chunk is
//! sent, so a request stopped before then leaves none, and an extension that ends on an assistant
//! message is a 500, as the template's `continue_final_message` is. `DELETE /v1/sessions/<id>`
//! drops what the session of that `X-Session-Id` kept.

use std::collections::HashMap;
use std::io::Write;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// What the door keeps for a response id.
#[derive(Clone)]
struct Kept {
    hash: String,
    conversation: Vec<Value>,
    /// The `X-Session-Id` that made it.
    session: Option<String>,
}

/// One DELETE as the door took it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub path: String,
    pub authorization: Option<String>,
}

/// One POST as the door took it.
#[derive(Debug, Clone)]
pub struct Posted {
    pub body: Value,
    /// The conversation the request stood for, the kept one included.
    pub conversation: Vec<Value>,
    /// The `previous_response_id` it named, if any.
    pub previous: Option<String>,
    /// The id it answered with.
    pub id: String,
    /// How many messages the server prefilled for it.
    pub prefilled: usize,
    /// Its `x-llama-priority` header.
    pub priority: Option<String>,
    /// Its `x-session-id` header.
    pub session: Option<String>,
}

#[derive(Default)]
struct State {
    kept: HashMap<String, Kept>,
    posted: Vec<Posted>,
    next: u64,
    /// The next POST sends one chunk and then holds the stream open until the client goes away.
    stall: bool,
    deleted: Vec<Deleted>,
    /// Statuses the next DELETEs answer instead of a release; 0 closes the connection unanswered.
    refusals: std::collections::VecDeque<u16>,
}

/// What each kept state counts for in a release's `bytes_freed`.
pub const STATE_BYTES: u64 = 1000;

/// The door and what it was sent.
pub struct DeltaDoor {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl DeltaDoor {
    /// Every POST it answered or refused, in order.
    pub fn posted(&self) -> Vec<Posted> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .posted
            .clone()
    }

    /// Every DELETE it was sent, in order.
    pub fn deleted(&self) -> Vec<Deleted> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .deleted
            .clone()
    }

    /// Answer the next DELETEs with these statuses, one each; 0 closes the connection unanswered.
    pub fn refuse_deletes(&self, statuses: &[u16]) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .refusals
            .extend(statuses);
    }

    /// The next request is held open after its first chunk, and keeps no id.
    pub fn stall_next(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).stall = true;
    }

    /// A server restart: every kept state is gone, so the next delta misses.
    pub fn restart(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .kept
            .clear();
    }
}

/// The contract's span: byte 0 through the closing `}` of the last element of `messages`.
fn hashed_span(body: &[u8]) -> &[u8] {
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    let mut key_start = None;
    let mut list_open = false;
    for (i, &c) in body.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
                if depth == 1
                    && !list_open
                    && let Some(s) = key_start
                    && &body[s..=i] == b"\"messages\""
                    && body[i + 1..].starts_with(b":[")
                {
                    list_open = true;
                }
            }
            continue;
        }
        match c {
            b'"' => {
                in_str = true;
                key_start = Some(i);
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 1 && c == b']' && list_open {
                    return &body[..i];
                }
            }
            _ => {}
        }
    }
    body
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn sse(id: &str, text: &str, state: &Value) -> String {
    let generated = if text.is_empty() { 0 } else { 1 };
    let delta = if text.is_empty() {
        json!({})
    } else {
        json!({"content": text})
    };
    let first = json!({"id": id, "choices": [{"delta": delta}]});
    let last = json!({"id": id, "choices": [{"delta": {}, "finish_reason": "stop"}], "delta_state": state});
    let usage = json!({"id": id, "choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": generated}});
    format!("data: {first}\n\ndata: {last}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
}

fn miss(reason: &str) -> Reply {
    Reply::Whole(
        409,
        String::new(),
        json!({"error": {"code": "resend_full", "type": "delta_miss", "reason": reason,
            "message": "resend the full conversation"}})
        .to_string(),
    )
}

/// What the door does with one POST.
enum Reply {
    Whole(u16, String, String),
    /// Headers and the first chunk, then held open; no id is kept.
    Stall(String),
}

fn header_of(head: &str, name: &str) -> Option<String> {
    head.lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().to_string())
}

/// `DELETE /v1/sessions/<id>`: the status and the body.
fn release(state: &Mutex<State>, head: &str, path: &str) -> (u16, String) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.deleted.push(Deleted {
        path: path.to_string(),
        authorization: header_of(head, "authorization"),
    });
    if let Some(status) = st.refusals.pop_front() {
        return (status, json!({"error": {"message": "refused"}}).to_string());
    }
    let id = path.rsplit('/').next().unwrap_or("");
    let before = st.kept.len();
    st.kept.retain(|_, k| k.session.as_deref() != Some(id));
    let gone = (before - st.kept.len()) as u64;
    let body = json!({"seats": gone, "ram_entries": 0, "disk_records": 0, "lineage": 0,
        "bytes_freed": gone * STATE_BYTES, "deferred": false});
    (200, body.to_string())
}

fn answer(state: &Mutex<State>, head: &str, raw: &[u8]) -> Reply {
    let body: Value = serde_json::from_slice(raw).unwrap_or_default();
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    let priority = header_of(head, "x-llama-priority");
    let session = header_of(head, "x-session-id");
    let prefill_only = body.get("max_tokens").and_then(Value::as_u64) == Some(0);
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let previous = body
        .get("previous_response_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let (conversation, hit) = match &previous {
        Some(id) => {
            let Some(kept) = st.kept.get(id).cloned() else {
                st.posted.push(Posted {
                    body,
                    conversation: Vec::new(),
                    previous,
                    id: String::new(),
                    prefilled: 0,
                    priority,
                    session,
                });
                return miss("unknown_id");
            };
            if body["conversation_hash"].as_str() != Some(kept.hash.as_str()) {
                return miss("hash_mismatch");
            }
            let mut c = kept.conversation;
            c.extend(messages.iter().cloned());
            (c, "ram")
        }
        None => (messages.clone(), "full"),
    };
    if prefill_only
        && conversation
            .last()
            .is_some_and(|m| m["role"] == "assistant")
    {
        return Reply::Whole(
            500,
            String::new(),
            json!({"error": {"message": "continue_final_message is not supported by this template"}})
                .to_string(),
        );
    }
    st.next += 1;
    let id = format!("chatcmpl-{}", st.next);
    if std::mem::take(&mut st.stall) {
        st.posted.push(Posted {
            body,
            conversation,
            previous,
            id: String::new(),
            prefilled: 0,
            priority,
            session,
        });
        let first = json!({"id": id, "choices": [{"delta": {}}]});
        return Reply::Stall(format!("data: {first}\n\n"));
    }
    // Kept with the final chunk: what was answered whole.
    st.kept.insert(
        id.clone(),
        Kept {
            hash: sha(hashed_span(raw)),
            conversation: conversation.clone(),
            session: session.clone(),
        },
    );
    let state_v = json!({"response_id": id, "tier": "seat", "age_s": 0, "hit": hit,
        "prefilled": messages.len(), "reused": conversation.len() - messages.len()});
    st.posted.push(Posted {
        body,
        conversation,
        previous,
        id: id.clone(),
        prefilled: messages.len(),
        priority,
        session,
    });
    let headers = format!("x-llama-delta-hit: {hit}\r\n");
    let text = if prefill_only { "" } else { "ok" };
    Reply::Whole(200, headers, sse(&id, text, &state_v))
}

/// Start a door on a loopback port.
pub fn start() -> DeltaDoor {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let base = format!("http://{}", listener.local_addr().expect("its address"));
    let state = Arc::new(Mutex::new(State::default()));
    let st = state.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(conn) = conn else { continue };
            let st = st.clone();
            // One thread a connection: a held stream must not keep the next request waiting.
            std::thread::spawn(move || serve(conn, &st));
        }
    });
    DeltaDoor {
        url: format!("{base}/v1/chat/completions"),
        state,
    }
}
/// Answer one connection.
fn serve(mut conn: std::net::TcpStream, st: &Mutex<State>) {
    let Ok(req) = super::http::read_request(&mut conn) else {
        return;
    };
    let (status, headers, text, kind) = if req.line().starts_with("GET") {
        (
            200,
            String::new(),
            json!({"delta_turns": {"enabled": true}}).to_string(),
            "application/json",
        )
    } else if req.line().starts_with("DELETE") {
        let (status, body) = release(st, &req.head, req.path());
        if status == 0 {
            return;
        }
        (status, String::new(), body, "application/json")
    } else {
        match answer(st, &req.head, &req.body) {
            Reply::Whole(s, h, t) => {
                let kind = if s == 200 {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                (s, h, t, kind)
            }
            Reply::Stall(first) => {
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 X\r\nContent-Type: text/event-stream\r\nx-llama-delta-hit: ram\r\nConnection: close\r\n\r\n{first}"
                );
                // Held open and silent until the client goes away; no final chunk, so no id.
                let _ = conn.flush();
                let _ = conn.set_read_timeout(Some(std::time::Duration::from_millis(10)));
                let mut byte = [0u8; 1];
                for _ in 0..6000 {
                    match conn.peek(&mut byte) {
                        Ok(0) => break,
                        Ok(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => break,
                    }
                }
                return;
            }
        }
    };
    let _ = write!(
        conn,
        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = conn.flush();
    super::http::finish(conn);
}
