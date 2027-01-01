//! Delta turns against a fake door that implements the server contract (llama.cpp fork,
//! `docs/delta-turns.md`): it keeps each response's conversation under its id, checks the hash
//! over the bytes of the request that produced it, and answers `409 resend_full` on a miss.

use std::collections::HashMap;
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use letibot_backend::{MessagesBackend, StreamFlow, TurnRequest};
use letibot_provider::delta_turns::{Chain, DeltaTurns, Turn};
use letibot_provider::openai::{Heard, OpenAiProvider};
use letibot_provider::{Credentials, Preset, Protocol, presets};
use letibot_transcript::{Speaker, SystemOrigin, ToolCall, ToolOutcome, TranscriptItem, UserPart};
use serde_json::Value;
use sha2::{Digest, Sha256};

mod common;

/// How the fake treats a request that names a previous response.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The contract.
    Delta,
    /// An older server: `/props` says enabled (a stale proxy, a restart into an old build), but
    /// the fields are ignored, no hit header goes, and the tail is answered as the whole
    /// conversation.
    Ignores,
    /// A server built with delta turns, running without `--delta-turns`: a delta is `409
    /// resend_full` (reason `disabled`) and no hit header goes.
    Disabled,
}

/// How the fake's miss reaches the client: the contract's 409, or a form it takes once the head has
/// already gone out, or a proxy's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissAs {
    Status(u16),
    /// Early queue headers, then the error as an event: what darwin sends to a queued request.
    QueuedEvent,
    /// The contract's in-stream form: the queue comments, then the error with the `status` it
    /// would have had as the stream's one event, then the end.
    StatusEvent,
    /// The hit header (`gone`) on a 200, then the error as an event.
    Event,
    /// An error event on a 200 with none of the server's headers.
    BareEvent,
    /// A 200 whose whole body is the error's JSON, behind early queue headers.
    Json,
}

impl MissAs {
    /// Status, headers, content type and body for the miss `error`.
    fn dress(self, error: String) -> (u16, String, String, &'static str) {
        const QUEUED: &str = "x-llama-queue-position: 3\r\nx-llama-queue-depth: 3\r\n";
        const SSE: &str = "text/event-stream";
        const JSON: &str = "application/json";
        let event = format!("event: error\ndata: {error}\n\n");
        match self {
            MissAs::Status(s) => (s, String::new(), error, JSON),
            MissAs::QueuedEvent => (
                200,
                QUEUED.into(),
                format!(": queued 3/3\n\n: seated\n\n{event}"),
                SSE,
            ),
            MissAs::StatusEvent => {
                let mut error: Value = serde_json::from_str(&error).unwrap();
                error["error"]["status"] = 409.into();
                (
                    200,
                    QUEUED.into(),
                    format!(": queued 3/3\n\n: queued 1/3\n\ndata: {error}\n\n"),
                    SSE,
                )
            }
            MissAs::Event => (200, "x-llama-delta-hit: gone\r\n".into(), event, SSE),
            MissAs::BareEvent => (200, String::new(), event, SSE),
            MissAs::Json => (200, QUEUED.into(), error, JSON),
        }
    }
}

/// What the server keeps for a response id.
#[derive(Clone)]
struct Kept {
    hash: String,
    conversation: Vec<Value>,
    params: String,
}

#[derive(Default)]
struct State {
    kept: HashMap<String, Kept>,
    /// Every POST body, in order.
    bodies: Vec<String>,
    /// Every POST head, lower-cased, in order.
    heads: Vec<String>,
    /// The conversation each answered POST was taken as, in order.
    conversations: Vec<Vec<Value>>,
    props_asked: usize,
    next: u64,
    /// The next answer keeps no record (`delta_state.response_id: null`), as for media.
    no_record: bool,
    /// Every answer from now on names the response's OWN id beside the reason that says nothing
    /// was kept (`tier: "gone"`, `reason: "media_at_the_seam"`) and records nothing under it -
    /// darwin at a media seam, where every turn ends on a screenshot. Unlike `no_record` this
    /// stays on until the test turns it off: the seam is a property of the session's turns.
    no_record_named: bool,
    /// The next POST that names no previous response - a full body - gets one chunk and then the
    /// stream ends, as a door restarting under that request does: no `finish_reason`, no `[DONE]`,
    /// and no id kept. A delta asked before it is answered as the contract says.
    cut_full: bool,
}

struct Door {
    url: String,
    state: Arc<Mutex<State>>,
    mode: Arc<Mutex<Mode>>,
    miss_as: Arc<Mutex<MissAs>>,
    enabled: Arc<Mutex<bool>>,
}

impl Door {
    fn bodies(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .bodies
            .iter()
            .map(|b| serde_json::from_str(b).unwrap())
            .collect()
    }

    /// A server restart: every kept state is gone.
    fn restart(&self) {
        self.state.lock().unwrap().kept.clear();
    }

    /// The next request for a FULL body is answered with one chunk and then the stream is closed,
    /// as a door restarting under that request does: no `finish_reason`, no `[DONE]`, no id kept.
    /// The delta whose miss asks for it is answered as the contract says.
    fn cut_next_full(&self) {
        self.state.lock().unwrap().cut_full = true;
    }

    fn last_conversation(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .conversations
            .last()
            .cloned()
            .unwrap()
    }
}

/// The contract's span: byte 0 through the closing `}` of the last element of the top-level
/// `messages`, found by scanning the bytes, never by re-serializing.
fn hashed_span(body: &[u8]) -> &[u8] {
    let (mut depth, mut in_str, mut esc) = (0i32, false, false);
    let mut key_start = None;
    let mut list_open = None;
    for (i, &c) in body.iter().enumerate() {
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
                if depth == 1
                    && list_open.is_none()
                    && let Some(s) = key_start
                    && &body[s..=i] == b"\"messages\""
                    && body[i + 1..].starts_with(b":[")
                {
                    list_open = Some(i + 2);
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
                if depth == 1 && c == b']' && list_open.is_some() {
                    return &body[..i];
                }
            }
            _ => {}
        }
    }
    panic!("no messages list in the body");
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn params_of(v: &Value) -> String {
    let mut m = serde_json::Map::new();
    for k in [
        "tools",
        "chat_template_kwargs",
        "reasoning_effort",
        "thinking",
    ] {
        if let Some(x) = v.get(k) {
            m.insert(k.into(), x.clone());
        }
    }
    Value::Object(m).to_string()
}

fn sse(id: &str, state: &Value) -> String {
    format!(
        "data: {{\"id\":\"{id}\",\"choices\":[{{\"delta\":{{\"content\":\"ok\"}}}}]}}\n\n\
         data: {{\"id\":\"{id}\",\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"delta_state\":{state}}}\n\n\
         data: {{\"id\":\"{id}\",\"choices\":[],\"usage\":{{\"prompt_tokens\":10,\"completion_tokens\":1}}}}\n\n\
         data: [DONE]\n\n"
    )
}

fn answer(state: &Mutex<State>, mode: Mode, raw: &[u8]) -> (u16, String, String) {
    let body: Value = serde_json::from_slice(raw).expect("the client sent JSON");
    let mut st = state.lock().unwrap();
    st.bodies.push(String::from_utf8_lossy(raw).into_owned());
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let prev = body.get("previous_response_id").and_then(Value::as_str);
    let (conversation, hit) = match (prev, mode) {
        (Some(_), Mode::Disabled) => return miss("disabled"),
        (Some(id), Mode::Delta) => {
            assert!(!messages.is_empty(), "a delta tail must not be empty");
            let parts = messages.iter().filter_map(|m| m["content"].as_array());
            if parts.flatten().any(|p| p["type"] != "text") {
                return miss("media");
            }
            let Some(kept) = st.kept.get(id).cloned() else {
                return miss("unknown_id");
            };
            if body["conversation_hash"].as_str() != Some(kept.hash.as_str()) {
                return miss("hash_mismatch");
            }
            if params_of(&body) != kept.params {
                return miss("params_changed");
            }
            let mut c = kept.conversation;
            c.extend(messages);
            (c, "ram")
        }
        _ => (messages, "full"),
    };
    st.next += 1;
    let id = format!("chatcmpl-{}", st.next);
    let state = if std::mem::take(&mut st.no_record) {
        serde_json::json!({
            "response_id": null, "tier": "gone", "age_s": 0, "hit": hit, "reason": "media",
        })
    } else if st.no_record_named {
        // The media-seam answer: the response's own id, and the same breath saying nothing was
        // kept. Nothing goes into `kept` under that id, so any later delta naming it misses.
        serde_json::json!({
            "response_id": id, "tier": "gone", "age_s": 0, "hit": hit,
            "reason": "media_at_the_seam",
        })
    } else {
        let kept = Kept {
            hash: sha(hashed_span(raw)),
            conversation: conversation.clone(),
            params: params_of(&body),
        };
        st.kept.insert(id.clone(), kept);
        serde_json::json!({
            "response_id": id, "tier": "seat", "age_s": 0, "hit": hit, "prefilled": 7,
            "reused": 100, "host_ms": 3.1,
        })
    };
    st.conversations.push(conversation);
    // Every 200 of a server in delta mode names the hit, `full` included.
    let headers = match mode {
        Mode::Delta => format!("x-llama-delta-hit: {hit}\r\nx-llama-delta-host-ms: 3.1\r\n"),
        _ => String::new(),
    };
    (200, headers, sse(&id, &state))
}

fn miss(reason: &str) -> (u16, String, String) {
    (
        409,
        String::new(),
        format!(
            "{{\"error\":{{\"code\":\"resend_full\",\"type\":\"delta_miss\",\"reason\":\"{reason}\",\"message\":\"resend the full conversation\"}}}}"
        ),
    )
}

fn door(mode: Mode) -> Door {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Arc::new(Mutex::new(State::default()));
    let mode = Arc::new(Mutex::new(mode));
    let enabled = Arc::new(Mutex::new(true));
    let miss_as = Arc::new(Mutex::new(MissAs::Status(409)));
    let (st, md, en) = (state.clone(), mode.clone(), enabled.clone());
    let form = miss_as.clone();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let Ok(mut conn) = conn else { continue };
            let Ok(req) = common::read_request(&mut conn) else {
                continue;
            };
            let (status, headers, text, kind) = if req.line().starts_with("GET") {
                st.lock().unwrap().props_asked += 1;
                let on = *en.lock().unwrap();
                (
                    200,
                    String::new(),
                    format!("{{\"delta_turns\":{{\"enabled\":{on}}}}}"),
                    "application/json",
                )
            } else {
                st.lock().unwrap().heads.push(req.head.to_ascii_lowercase());
                // The cut is for the request a miss asks for, not for the delta that missed: a
                // door restarting under the FULL body leaves the answer in halves and no id kept.
                let full_body = serde_json::from_slice::<Value>(&req.body)
                    .ok()
                    .is_some_and(|v| v.get("previous_response_id").is_none());
                if full_body && std::mem::take(&mut st.lock().unwrap().cut_full) {
                    // One chunk of answer, then a FIN: the request is recorded, its stream is not
                    // finished, and no id is kept for it - a door restarted under the request.
                    let raw = String::from_utf8_lossy(&req.body).into_owned();
                    st.lock().unwrap().bodies.push(raw);
                    let _ = write!(
                        conn,
                        "HTTP/1.1 200 X\r\nContent-Type: text/event-stream\r\n\
                         x-llama-delta-hit: full\r\nConnection: close\r\n\r\n\
                         data: {{\"id\":\"chatcmpl-cut\",\"choices\":[{{\"delta\":{{\"content\":\"half an\"}}}}]}}\n\n"
                    );
                    let _ = conn.flush();
                    common::finish(conn);
                    continue;
                }
                let m = *md.lock().unwrap();
                let (s, h, t) = answer(&st, m, &req.body);
                if s == 409 {
                    form.lock().unwrap().dress(t)
                } else {
                    (s, h, t, "text/event-stream")
                }
            };
            let _ = write!(
                conn,
                "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = conn.flush();
            common::finish(conn);
        }
    });
    Door {
        url: format!("{base}/v1/chat/completions"),
        state,
        mode,
        miss_as,
        enabled,
    }
}

static PRESET: Preset = Preset {
    name: "darwin-delta-test",
    url: "http://127.0.0.1:9/v1/chat/completions",
    protocol: Protocol::ChatCompletions,
    ..presets::OPENAI
};

fn chain_path() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "delta-turns-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("delta-chain.json")
}

type Rows = Arc<Mutex<Vec<Turn>>>;
type Heards = Arc<Mutex<Vec<(Heard, String)>>>;

fn provider(door: &Door, chain: &Path, rows: &Rows, heard: &Heards) -> OpenAiProvider {
    provider_with(door, chain, rows, heard, true)
}

fn provider_with(
    door: &Door,
    chain: &Path,
    rows: &Rows,
    heard: &Heards,
    resend_on_miss: bool,
) -> OpenAiProvider {
    let creds = Credentials {
        key: String::new(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(door.url.clone()),
    };
    let rows = rows.clone();
    let heard = heard.clone();
    OpenAiProvider::new(&PRESET, Some("darwin"), creds)
        .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
        .with_self_hosted(true)
        .with_mid_system(Some(letibot_provider::MidSystem::AsUser))
        .with_session("s-delta")
        .with_notes(Arc::new(move |h, s| heard.lock().unwrap().push((h, s))))
        .with_delta_turns(Some(DeltaTurns {
            chain: Chain::at(chain),
            resend_on_miss,
            sink: Some(Arc::new(move |t: &Turn| {
                rows.lock().unwrap().push(t.clone())
            })),
        }))
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Speaker::Operator,
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn said(text: &str, calls: &[(&str, &str)]) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: calls
            .iter()
            .map(|(id, args)| ToolCall {
                id: (*id).into(),
                name: "bash".into(),
                arguments: (*args).into(),
            })
            .collect(),
        truncated: false,
    }
}

fn result(id: &str, payload: &str) -> TranscriptItem {
    TranscriptItem::ToolResult {
        call_id: id.into(),
        name: "bash".into(),
        outcome: ToolOutcome::Ok,
        payload: payload.into(),
        edits: Vec::new(),
        origin: None,
        media: None,
        ran_ms: None,
        decision: None,
        blobs: Vec::new(),
    }
}

/// Each turn is the previous one plus the model's answer and what came back.
fn turns() -> Vec<Vec<TranscriptItem>> {
    let t1 = vec![
        TranscriptItem::System {
            text: "Project notes: keep diffs small.".into(),
            origin: SystemOrigin::Update,
        },
        user("What is in this directory?"),
    ];
    let mut t2 = t1.clone();
    t2.extend([
        said("", &[("call_1", r#"{"command":"ls"}"#)]),
        result("call_1", "src\nCargo.toml\n"),
    ]);
    let mut t3 = t2.clone();
    t3.extend([said("A Rust crate.", &[]), user("And src?")]);
    let mut t4 = t3.clone();
    t4.extend([
        said("", &[("call_2", r#"{"command":"ls src"}"#)]),
        result("call_2", "lib.rs\n"),
    ]);
    vec![t1, t2, t3, t4]
}

fn tools() -> Vec<String> {
    vec![
        r#"{"name":"bash","description":"Run a command.","parameters":{"type":"object","properties":{"command":{"type":"string"}}}}"#.into(),
    ]
}

const SYSTEM: &str = "You are a careful assistant.";

/// The request `run` makes, for the attempts that are not expected to be answered.
fn request<'a>(tools: &'a [String], items: &'a [TranscriptItem]) -> TurnRequest<'a> {
    TurnRequest {
        system: SYSTEM,
        tools_json: tools,
        items,
        tail: &[],
        max_output_tokens: Some(1000),
        thinking: None,
        json: false,
    }
}

fn run(p: &OpenAiProvider, tools: &[String], items: &[TranscriptItem]) {
    p.complete(&request(tools, items), &mut |_| StreamFlow::Continue)
        .expect("the turn is answered");
}

/// What the client's full body for `items` holds as `messages`.
fn full_messages(p: &OpenAiProvider, tools: &[String], items: &[TranscriptItem]) -> Vec<Value> {
    p.body(&request(tools, items)).unwrap()["messages"]
        .as_array()
        .unwrap()
        .clone()
}

fn outcomes(rows: &Rows) -> Vec<&'static str> {
    rows.lock()
        .unwrap()
        .iter()
        .map(|t| t.outcome.word())
        .collect()
}

fn setup(mode: Mode) -> (Door, PathBuf, Rows, Heards) {
    (door(mode), chain_path(), Rows::default(), Heards::default())
}

#[test]
fn a_hit_sends_only_the_tail_and_the_server_holds_the_whole_conversation() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    for items in &t {
        run(&p, &tools, items);
        assert_eq!(
            d.last_conversation(),
            full_messages(&p, &tools, items),
            "the server's conversation is the client's full one"
        );
    }
    assert_eq!(outcomes(&rows), ["no_state", "hit", "hit", "hit"]);
    let bodies = d.bodies();
    assert!(bodies[0].get("previous_response_id").is_none());
    assert_eq!(bodies[1]["previous_response_id"], "chatcmpl-1");
    assert_eq!(bodies[3]["previous_response_id"], "chatcmpl-3");
    // The tail is the stored assistant reply and what came back.
    assert_eq!(bodies[1]["messages"].as_array().unwrap().len(), 2);
    for r in rows.lock().unwrap().iter().skip(1) {
        assert!(r.saved_bytes() > 0, "a hit saves bytes");
        assert_eq!(r.hit_header.as_deref(), Some("ram"));
        assert_eq!(r.reported.as_ref().unwrap().tier.as_deref(), Some("seat"));
    }
    assert!(heard.lock().unwrap().is_empty(), "a hit says nothing");
    // A delta body keeps the full body's order: the stable fields, the list, then every
    // per-request field, the delta's own last.
    for b in &bodies[1..] {
        let k: Vec<&String> = b.as_object().unwrap().keys().collect();
        assert_eq!(k[..3], ["model", "tools", "messages"], "{b}");
        assert_eq!(
            k[k.len() - 2..],
            ["previous_response_id", "conversation_hash"],
            "{b}"
        );
    }
    let raw = d.state.lock().unwrap().bodies.clone();
    for (head, body) in d.state.lock().unwrap().heads.iter().zip(&raw) {
        assert!(head.contains("\r\nx-session-id: s-delta\r\n"), "{head}");
        assert!(
            head.contains(&format!("\r\ncontent-length: {}\r\n", body.len())),
            "{head}"
        );
        assert!(!head.contains("transfer-encoding"), "{head}");
    }
}

#[test]
fn a_resend_full_answer_sends_the_full_body_once_in_the_same_turn_and_says_so() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    // The state was evicted from every tier.
    d.restart();
    run(&p, &tools, &t[1]);
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[1]));
    let bodies = d.bodies();
    assert_eq!(bodies.len(), 3, "one delta, then one full body");
    assert!(bodies[1].get("previous_response_id").is_some());
    assert!(bodies[2].get("previous_response_id").is_none());
    assert!(bodies[2].get("conversation_hash").is_none());
    assert_eq!(outcomes(&rows), ["no_state", "resend_full"]);
    assert!(rows.lock().unwrap()[1].wasted_bytes > 0);
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0].0, Heard::FullReprefill);
    assert!(
        heard[0].1.contains("resend_full, unknown_id"),
        "{}",
        heard[0].1
    );
    assert_eq!(
        rows.lock().unwrap()[1].miss_reason.as_deref(),
        Some("unknown_id")
    );
    drop(heard);
    // The full answer's id is the next delta's.
    run(&p, &tools, &t[2]);
    assert_eq!(outcomes(&rows), ["no_state", "resend_full", "hit"]);
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[2]));
}

/// A delta the door refuses with a reason that says it holds nothing usable for the id named, and
/// the full body it asks for cut halfway through its answer. The chain named that dead id, and the
/// next attempt sent it as a delta again: a second 409 and half a minute more. The miss drops the
/// chain, so the retry is a full send, and the answer after it starts a chain again. The two dead
/// shapes are a record that is gone (`unknown_id`) and one that is not this hash's
/// (`hash_mismatch`): the same delta fails the same way twice on either.
#[test]
fn a_full_resend_cut_mid_answer_is_retried_as_a_full_send_not_the_dead_delta() {
    for lose in ["unknown_id", "hash_mismatch"] {
        let (d, chain, rows, heard) = setup(Mode::Delta);
        let p = provider(&d, &chain, &rows, &heard);
        let tools = tools();
        let t = turns();
        run(&p, &tools, &t[0]);
        if lose == "unknown_id" {
            d.restart();
        } else {
            let mut link: Value =
                serde_json::from_str(&std::fs::read_to_string(&chain).unwrap()).unwrap();
            link["wire_hash"] = Value::String("0".repeat(64));
            std::fs::write(&chain, link.to_string()).unwrap();
        }
        d.cut_next_full();
        p.complete(&request(&tools, &t[1]), &mut |_| StreamFlow::Continue)
            .expect_err("a stream cut before its end is not an answer");
        assert!(
            Chain::at(&chain).load().is_none(),
            "{lose}: the miss said the door holds nothing for that id, so the chain went with it"
        );
        // The retry sends the whole conversation, not the id the door already refused.
        run(&p, &tools, &t[1]);
        let bodies = d.bodies();
        assert_eq!(bodies.len(), 4, "{lose}: full, delta, cut full, full again");
        assert!(bodies[1].get("previous_response_id").is_some());
        for b in [&bodies[2], &bodies[3]] {
            assert!(b.get("previous_response_id").is_none(), "{lose}: {b}");
        }
        assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[1]));
        // And the turn after the answered full send is a delta on the chain it wrote.
        run(&p, &tools, &t[2]);
        let bodies = d.bodies();
        assert_eq!(bodies.len(), 5, "{lose}");
        assert_eq!(bodies[4]["previous_response_id"], "chatcmpl-2", "{lose}");
        assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[2]));
        // The cut attempt recorded nothing, as it always did: it ended before any row was filed.
        assert_eq!(outcomes(&rows), ["no_state", "no_state", "hit"], "{lose}");
    }
}

#[test]
fn a_hash_the_server_does_not_hold_is_answered_by_the_full_body() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    let mut link: Value = serde_json::from_str(&std::fs::read_to_string(&chain).unwrap()).unwrap();
    link["wire_hash"] = Value::String("0".repeat(64));
    std::fs::write(&chain, link.to_string()).unwrap();
    run(&p, &tools, &t[1]);
    assert_eq!(outcomes(&rows), ["no_state", "resend_full"]);
    assert_eq!(d.bodies().len(), 3);
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[1]));
}

#[test]
fn a_history_rewritten_since_the_last_turn_goes_full_without_asking() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[1]);
    // A spill rewrote an older tool result.
    let mut changed = t[2].clone();
    changed[3] = result("call_1", "[spilled to a file]");
    run(&p, &tools, &changed);
    assert_eq!(outcomes(&rows), ["no_state", "prefix_changed"]);
    assert_eq!(d.bodies().len(), 2, "no delta went");
    assert!(d.bodies()[1].get("previous_response_id").is_none());
    assert_eq!(heard.lock().unwrap().len(), 1, "a re-prefill is said");
}

#[test]
fn a_server_restart_is_a_miss_and_the_door_is_asked_again() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    run(&p, &tools, &t[1]);
    let asked = d.state.lock().unwrap().props_asked;
    d.restart();
    run(&p, &tools, &t[2]);
    assert_eq!(outcomes(&rows), ["no_state", "hit", "resend_full"]);
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[2]));
    run(&p, &tools, &t[3]);
    assert_eq!(outcomes(&rows)[3], "hit");
    assert!(
        d.state.lock().unwrap().props_asked > asked,
        "a miss drops the cached /props answer"
    );
}

#[test]
fn a_daemon_restart_continues_the_chain_from_disk() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let tools = tools();
    let t = turns();
    run(&provider(&d, &chain, &rows, &heard), &tools, &t[0]);
    let again = provider(&d, &chain, &rows, &heard);
    run(&again, &tools, &t[1]);
    assert_eq!(outcomes(&rows), ["no_state", "hit"]);
}

#[test]
fn a_compaction_forgets_the_chain_and_a_fold_never_sends_a_delta() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[2]);
    let folded = vec![
        TranscriptItem::System {
            text: "Summary: listed the directory; it is a Rust crate.".into(),
            origin: SystemOrigin::Update,
        },
        user("And src?"),
    ];
    // Even without the reset, the prefix check refuses a delta over a folded history.
    run(&p, &tools, &folded);
    // What the harness does when a fold or a rolling swap lands (`fork_onto`).
    letibot_provider::delta_turns::forget_after_fold(&chain);
    assert!(Chain::at(&chain).folded());
    let mut next = folded.clone();
    next.extend([
        said("", &[("call_9", r#"{"command":"ls src"}"#)]),
        result("call_9", "lib.rs\n"),
    ]);
    run(&p, &tools, &next);
    let mut after = next.clone();
    after.extend([said("One file.", &[]), user("Thanks.")]);
    run(&p, &tools, &after);
    assert_eq!(
        outcomes(&rows),
        ["no_state", "prefix_changed", "full_after_swap", "hit"]
    );
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &after));
    let bodies = d.bodies();
    assert!(
        bodies[..3]
            .iter()
            .all(|b| b.get("previous_response_id").is_none())
    );
    // The swap's own full send is expected: only the unreset prefix change was said.
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert!(heard[0].1.contains("history changed"), "{}", heard[0].1);
}

#[test]
fn a_server_that_ignores_the_delta_is_not_believed_and_the_full_body_goes() {
    let (d, chain, rows, heard) = setup(Mode::Ignores);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    run(&p, &tools, &t[1]);
    assert_eq!(outcomes(&rows), ["no_state", "not_honoured"]);
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[1]));
    // Distrusted: no delta again even though `/props` still says enabled.
    *d.mode.lock().unwrap() = Mode::Delta;
    run(&p, &tools, &t[2]);
    assert_eq!(outcomes(&rows)[2], "not_enabled");
}

#[test]
fn a_door_whose_props_do_not_enable_it_never_gets_a_delta() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    *d.enabled.lock().unwrap() = false;
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    for items in turns() {
        run(&p, &tools, &items);
    }
    assert_eq!(
        outcomes(&rows),
        ["no_state", "not_enabled", "not_enabled", "not_enabled"]
    );
    assert!(heard.lock().unwrap().is_empty());
}

#[test]
fn a_door_without_delta_turns_sends_what_it_always_sent() {
    let d = door(Mode::Delta);
    let creds = Credentials {
        key: String::new(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(d.url.clone()),
    };
    let p = OpenAiProvider::new(&PRESET, Some("darwin"), creds)
        .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
        .with_self_hosted(true)
        .with_mid_system(Some(letibot_provider::MidSystem::AsUser))
        .with_session("s-delta");
    let tools = tools();
    for items in turns() {
        run(&p, &tools, &items);
    }
    assert!(
        d.bodies()
            .iter()
            .all(|b| b.get("previous_response_id").is_none())
    );
}

#[test]
fn the_key_is_off_unless_stated_and_only_on_a_door_we_host() {
    let dir = chain_path();
    let file = dir.with_file_name("providers.toml");
    std::fs::write(
        &file,
        "[provider.darwin-a]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"darwin\"\nhosting = \"self\"\ndelta_turns = true\n\n\
         [provider.darwin-b]\nprotocol = \"chat-completions\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\nmodel = \"darwin\"\nhosting = \"self\"\n\n\
         [provider.cloud-c]\nprotocol = \"chat-completions\"\nurl = \"https://example.invalid/v1/chat/completions\"\nmodel = \"m\"\nkey = \"x\"\ndelta_turns = true\n",
    )
    .unwrap();
    use letibot_provider::registry::delta_turns;
    assert!(delta_turns("darwin-a", Some(&file)));
    assert!(!delta_turns("darwin-b", Some(&file)));
    assert!(!delta_turns("cloud-c", Some(&file)));
}

#[test]
fn a_response_without_a_record_is_not_continued() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    d.state.lock().unwrap().no_record = true;
    run(&p, &tools, &t[0]);
    run(&p, &tools, &t[1]);
    run(&p, &tools, &t[2]);
    assert_eq!(outcomes(&rows), ["no_state", "no_record", "hit"]);
    assert_eq!(
        rows.lock().unwrap()[0]
            .reported
            .as_ref()
            .and_then(|r| r.reason.as_deref()),
        Some("media")
    );
    assert!(d.bodies()[1].get("previous_response_id").is_none());
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[2]));
}

#[test]
fn an_answer_naming_its_id_with_a_no_record_reason_is_never_deltaed_from() {
    // The media-seam storm, from the first turn: every answer names the response's own id and
    // says in the same breath that nothing was kept (`tier: "gone"`, `reason:
    // "media_at_the_seam"`). A link naming such an id costs a 409 on every later turn; the
    // session must go full and remember that, turn after turn, without the miss.
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    d.state.lock().unwrap().no_record_named = true;
    run(&p, &tools, &t[0]);
    run(&p, &tools, &t[1]);
    run(&p, &tools, &t[2]);
    assert_eq!(
        outcomes(&rows),
        ["no_state", "no_record", "no_record"],
        "the seam is remembered: every turn goes full as `no_record`"
    );
    let bodies = d.bodies();
    assert_eq!(bodies.len(), 3, "one request per turn: no 409 round trip");
    for b in &bodies[1..] {
        assert!(
            b.get("previous_response_id").is_none(),
            "a delta was tried from an id the server says it kept no record for"
        );
    }
    assert!(heard.lock().unwrap().is_empty(), "expected, so not said");
    // The seam passes: a turn the server records again resumes the deltas from THAT response.
    d.state.lock().unwrap().no_record_named = false;
    run(&p, &tools, &t[3]);
    assert_eq!(
        outcomes(&rows)[3],
        "no_record",
        "the chain still said no record"
    );
    let mut last = t[3].clone();
    last.extend([said("Done.", &[]), user("And?")]);
    run(&p, &tools, &last);
    assert_eq!(
        outcomes(&rows)[4],
        "hit",
        "the delta resumes from the recorded turn"
    );
    assert!(d.bodies()[4].get("previous_response_id").is_some());
}

#[test]
fn one_gone_miss_costs_one_full_send_and_no_second_409() {
    // The storm as measured: a delta misses 409 `gone`, the full body answers at a media seam -
    // its own id beside `reason: "media_at_the_seam"` - and the client kept that fresh dead id,
    // so every later turn ate another 409. One miss, one full send, and the next turn goes full
    // without trying anything.
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    run(&p, &tools, &t[1]);
    d.restart(); // the record behind the id is gone.
    d.state.lock().unwrap().no_record_named = true; // the full resend answers at a media seam.
    run(&p, &tools, &t[2]);
    run(&p, &tools, &t[3]);
    assert_eq!(
        outcomes(&rows),
        ["no_state", "hit", "resend_full", "no_record"],
        "the miss is eaten once, and the seam is remembered after it"
    );
    let bodies = d.bodies();
    assert_eq!(
        bodies.len(),
        5,
        "one delta, its 409, one full body, one full turn: no second delta was tried"
    );
    assert!(bodies[4].get("previous_response_id").is_none());
}

#[test]
fn a_server_restarted_without_delta_turns_is_a_miss_and_then_not_asked() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    run(&p, &tools, &t[1]);
    // Restarted without the flag, inside the /props cache's lifetime.
    *d.mode.lock().unwrap() = Mode::Disabled;
    *d.enabled.lock().unwrap() = false;
    d.restart();
    run(&p, &tools, &t[2]);
    assert_eq!(d.last_conversation(), full_messages(&p, &tools, &t[2]));
    run(&p, &tools, &t[3]);
    assert_eq!(
        outcomes(&rows),
        ["no_state", "hit", "resend_full", "not_enabled"]
    );
    assert_eq!(
        rows.lock().unwrap()[2].miss_reason.as_deref(),
        Some("disabled")
    );
}

#[test]
fn a_resend_full_in_any_form_sends_the_full_body_once_and_is_never_a_refusal() {
    // The bare event has no hit header, so the door is taken for one that ignored the delta.
    for (form, outcome, reason) in [
        (MissAs::Status(400), "resend_full", Some("unknown_id")),
        (MissAs::Status(503), "resend_full", Some("unknown_id")),
        (MissAs::QueuedEvent, "resend_full", Some("unknown_id")),
        (MissAs::StatusEvent, "resend_full", Some("unknown_id")),
        (MissAs::Event, "resend_full", Some("unknown_id")),
        (MissAs::Json, "resend_full", Some("unknown_id")),
        (MissAs::BareEvent, "not_honoured", None),
    ] {
        let (d, chain, rows, heard) = setup(Mode::Delta);
        *d.miss_as.lock().unwrap() = form;
        let p = provider(&d, &chain, &rows, &heard);
        let tools = tools();
        let t = turns();
        run(&p, &tools, &t[0]);
        d.restart();
        run(&p, &tools, &t[1]);
        let bodies = d.bodies();
        assert_eq!(bodies.len(), 3, "{form:?}: one delta, then one full body");
        assert!(bodies[1].get("previous_response_id").is_some(), "{form:?}");
        assert!(bodies[2].get("previous_response_id").is_none(), "{form:?}");
        assert_eq!(
            d.last_conversation(),
            full_messages(&p, &tools, &t[1]),
            "{form:?}"
        );
        assert_eq!(outcomes(&rows), ["no_state", outcome], "{form:?}");
        {
            let rows = rows.lock().unwrap();
            assert!(rows[1].wasted_bytes > 0, "{form:?}");
            assert_eq!(rows[1].miss_reason.as_deref(), reason, "{form:?}");
        }
        // The queued forms also say their place in the queue.
        let said = heard.lock().unwrap();
        let paid = said.iter().filter(|(h, _)| *h == Heard::FullReprefill);
        assert_eq!(paid.count(), 1, "{form:?}: said once");
        drop(said);
        if outcome == "resend_full" {
            run(&p, &tools, &t[2]);
            assert_eq!(outcomes(&rows)[2], "hit", "{form:?}: the chain goes on");
        }
    }
}

#[test]
fn a_shadow_chain_never_resends_whatever_form_the_miss_takes() {
    for form in [
        MissAs::Status(409),
        MissAs::QueuedEvent,
        MissAs::StatusEvent,
        MissAs::Json,
    ] {
        let (d, chain, rows, heard) = setup(Mode::Delta);
        *d.miss_as.lock().unwrap() = form;
        let p = provider_with(&d, &chain, &rows, &heard, false);
        let tools = tools();
        let t = turns();
        run(&p, &tools, &t[0]);
        d.restart();
        let req = TurnRequest {
            system: SYSTEM,
            tools_json: &tools,
            items: &t[1],
            tail: &[],
            max_output_tokens: Some(1000),
            thinking: None,
            json: false,
        };
        p.complete(&req, &mut |_| StreamFlow::Continue)
            .expect_err("a shadow's miss fails the request");
        assert_eq!(d.bodies().len(), 2, "{form:?}: no full body went");
        assert!(Chain::at(&chain).load().is_none(), "{form:?}: dropped");
        assert_eq!(outcomes(&rows), ["no_state", "resend_full"], "{form:?}");
    }
}

#[test]
fn new_messages_with_an_image_go_full_without_a_delta() {
    let (d, chain, rows, heard) = setup(Mode::Delta);
    let p = provider(&d, &chain, &rows, &heard);
    let tools = tools();
    let t = turns();
    run(&p, &tools, &t[0]);
    let mut seen = t[0].clone();
    seen.extend([
        said("Show me.", &[]),
        TranscriptItem::User {
            speaker: Speaker::Operator,
            parts: vec![
                UserPart::Text {
                    text: "This one.".into(),
                },
                UserPart::Image {
                    media_type: "image/png".into(),
                    data_ref: letibot_transcript::testing::data_ref(
                        "image/png",
                        &letibot_transcript::testing::png(8, 8),
                    ),
                },
            ],
        },
    ]);
    run(&p, &tools, &seen);
    assert!(
        d.bodies()[1].to_string().contains("image_url"),
        "the picture reached the door"
    );
    assert_eq!(d.bodies().len(), 2, "no delta was tried");
    assert!(d.bodies()[1].get("previous_response_id").is_none());
    assert_eq!(outcomes(&rows), ["no_state", "media"]);
    assert!(heard.lock().unwrap().is_empty(), "expected, so not said");
    // An image already in the history does not stop the next text-only delta.
    seen.extend([said("A square.", &[]), user("Thanks.")]);
    run(&p, &tools, &seen);
    assert_eq!(outcomes(&rows)[2], "hit");
}
