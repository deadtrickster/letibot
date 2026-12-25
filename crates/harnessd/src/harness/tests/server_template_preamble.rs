//! R588: on a door whose server renders the chat template (deepseek41: llama-server,
//! chat-completions), the session-volatile late tier and the harness's own system rows ride in a
//! user turn, so the leading system block the server pins its preamble checkpoint at is the shared
//! prefix and the tool definitions it attaches to it: two sessions and one session before and
//! after a compaction share every byte up to the end of the tools.

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The chat template `http://127.0.0.1:8090/props` served for DeepSeek V4.1 Flash, verbatim.
const DEEPSEEK: &str = include_str!("../../../tests/fixtures/deepseek-v4.1-flash.jinja");

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What one provider round was handed.
#[derive(Clone)]
struct Asked {
    system: String,
    tools_json: Vec<String>,
    items: Vec<TranscriptItem>,
}

#[derive(Clone, Default)]
struct Recorded(Arc<Mutex<Vec<Asked>>>);

impl Recorded {
    fn asked(&self) -> Vec<Asked> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl letibot_backend::MessagesBackend for Recorded {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "fleet"
    }
    fn model(&self) -> &str {
        "fleet-180b"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Asked {
                system: req.system.to_string(),
                tools_json: req.tools_json.to_vec(),
                items: req.items.to_vec(),
            });
        Ok(letibot_backend::Completion {
            text: "## Objective\n- a record of the work so far\n".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 3,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

fn a_config(
    dir: &std::path::Path,
    id: &str,
    scratch: &std::path::Path,
    providers: &std::path::Path,
) -> Config {
    let mut cfg = Config::for_this_box(dir);
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(providers.to_path_buf());
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.session_scratch = Some(scratch.to_path_buf());
    cfg.vocab_gguf = None;
    cfg.seat = crate::config::Seat::Coder;
    cfg.allow_bash = true;
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    cfg.unconfined = true;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.auto_compact = false;
    cfg.context_window = Some(262_144);
    cfg.store = Some(dir.join("sessions.db"));
    cfg.logs_root = Some(dir.join("logs"));
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    cfg.notes_home = Some(notes);
    cfg
}

fn open_session(
    dir: &std::path::Path,
    id: &str,
    scratch: &std::path::Path,
    providers: &std::path::Path,
) -> (Harness, Recorded) {
    let cfg = a_config(dir, id, scratch, providers);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let recorder = Recorded::default();
    h.provider = Some(Box::new(recorder.clone()));
    (h, recorder)
}

/// A loopback llama-server's `/props`: it reports the DeepSeek V4.1 chat template and nothing else.
fn a_props_stub() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let origin = format!("http://{}", listener.local_addr().expect("the address"));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { return };
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                }
            }
            let head = String::from_utf8_lossy(&head);
            let line = head.lines().next().unwrap_or("");
            let answer = if line.starts_with("GET /props") {
                let body = serde_json::json!({"chat_template": DEEPSEEK}).to_string();
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            };
            let _ = s.write_all(answer.as_bytes());
            let _ = s.flush();
        }
    });
    origin
}

/// The door as the daemon builds it for a `hosting = "self"` server that reports its template.
/// The name is this process's own, because what `/props` answered is remembered by door name for
/// the process's life.
fn a_server_templated_door(origin: &str) -> letibot_provider::OpenAiProvider {
    static N: AtomicUsize = AtomicUsize::new(0);
    let name = format!(
        "r588-stub-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    );
    let file = std::env::temp_dir()
        .join(format!("letibot-r588-{name}"))
        .join("providers.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\n\
             url = \"{origin}/v1/chat/completions\"\nmodel = \"deepseek-v4.1-flash\"\n\
             window = 262144\nhosting = \"self\"\n"
        ),
    )
    .unwrap();
    let preset = letibot_provider::registry::lookup(&name, Some(&file))
        .unwrap_or_else(|e| panic!("the door entry was refused: {e}"));
    let creds = letibot_provider::Credentials {
        key: String::new(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(format!("{origin}/v1/chat/completions")),
    };
    letibot_provider::OpenAiProvider::new(preset, Some("deepseek-v4.1-flash"), creds)
        .with_self_hosted(true)
}

/// The messages a chat-completions body carries, through the door's own answer about the shape.
fn built(
    provider: &letibot_provider::OpenAiProvider,
    asked: &Asked,
) -> (serde_json::Value, Vec<serde_json::Value>) {
    let body = body_of(provider, asked);
    let messages = body["messages"]
        .as_array()
        .expect("a messages array")
        .clone();
    (body, messages)
}

/// The messages before the first user turn: the leading system block the template renders the
/// tool definitions into, and the depth a server pins its preamble checkpoint at.
fn leading(messages: &[serde_json::Value]) -> &[serde_json::Value] {
    let end = messages
        .iter()
        .position(|m| m["role"] != "system")
        .unwrap_or(messages.len());
    &messages[..end]
}

/// Two sessions of one seat in one worktree differ only in the volatile tier: the leading system
/// block and the tool definitions are byte-identical, and the late block is in a user turn.
#[test]
fn two_sessions_share_the_leading_block_and_their_late_tier_rides_in_a_user_turn() {
    let own = OwnBox::new(
        "r588-two",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let dir = Scratch::new("r588-two");
    let origin = a_props_stub();
    let (mut a, rec_a) = open_session(
        dir.path(),
        "s-r588-a",
        &dir.path().join("scratch-a"),
        own.providers(),
    );
    let (mut b, rec_b) = open_session(
        dir.path(),
        "s-r588-b",
        &dir.path().join("scratch-b"),
        own.providers(),
    );
    a.submit_operator("hello").expect("the turn answers");
    b.submit_operator("hello").expect("the turn answers");
    let asked_a = rec_a.asked().remove(0);
    let asked_b = rec_b.asked().remove(0);
    let provider = a_server_templated_door(&origin);
    assert_eq!(
        provider.mid_system(),
        letibot_provider::MidSystem::AsUser,
        "a door whose /props reports a chat template answers as_user"
    );
    let (body_a, msgs_a) = built(&provider, &asked_a);
    let (body_b, msgs_b) = built(&provider, &asked_b);
    assert_eq!(
        leading(&msgs_a).len(),
        1,
        "the leading system block must be the shared prefix alone: {:?}",
        leading(&msgs_a)
    );
    assert_eq!(
        msgs_a[0]["content"], msgs_b[0]["content"],
        "two sessions must share every byte of the leading system message"
    );
    assert_eq!(
        body_a["tools"], body_b["tools"],
        "the tool definitions are shared"
    );
    let late_a = msgs_a[1]["content"].as_str().expect("a late text");
    let late_b = msgs_b[1]["content"].as_str().expect("a late text");
    assert_eq!(
        msgs_a[1]["role"], "user",
        "the late tier rides in a user turn"
    );
    assert!(
        late_a.starts_with(letibot_provider::messages::LATE_CONTEXT_HEAD),
        "the late block says it is the harness's: {}",
        &late_a[..late_a.len().min(120)]
    );
    assert!(late_a.contains("Session `s-r588-a` works in"), "{late_a}");
    assert!(late_b.contains("Session `s-r588-b` works in"), "{late_b}");
    assert_ne!(
        late_a, late_b,
        "the volatile tier is what the two sessions differ in"
    );
    assert!(
        msgs_a.iter().skip(1).all(|m| m["role"] != "system"),
        "no system turn after the leading block: {msgs_a:?}"
    );
}

/// One session before and after a compaction: the leading block and the tools do not move, and
/// the summary's record goes as a user turn with the conversation.
#[test]
fn a_compaction_leaves_the_leading_block_and_the_tools_alone() {
    let own = OwnBox::new(
        "r588-fold",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let dir = Scratch::new("r588-fold");
    let origin = a_props_stub();
    let (mut h, rec) = open_session(
        dir.path(),
        "s-r588-fold",
        &dir.path().join("scratch"),
        own.providers(),
    );
    h.submit_operator("first").expect("the turn answers");
    let before = rec.asked().remove(0);
    h.compact().expect("the fold lands");
    h.submit_operator("second").expect("the turn answers");
    let after = rec.asked().pop().expect("a turn after the fold");
    let provider = a_server_templated_door(&origin);
    let (body_before, msgs_before) = built(&provider, &before);
    let (body_after, msgs_after) = built(&provider, &after);
    assert_eq!(
        leading(&msgs_after).len(),
        1,
        "the fold and the turns after it leave the leading block the shared prefix alone: {:?}",
        leading(&msgs_after)
    );
    assert_eq!(
        msgs_before[0]["content"], msgs_after[0]["content"],
        "a compaction must not move the leading system message"
    );
    assert_eq!(
        body_before["tools"], body_after["tools"],
        "a compaction must not move the tool definitions"
    );
    let record = msgs_after
        .iter()
        .find(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains("Earlier conversation is replaced by this summary"))
        })
        .expect("the record is in the conversation");
    assert_eq!(
        record["role"], "user",
        "the summary's record is a normal message, never a system turn"
    );
    assert!(
        msgs_after.iter().skip(1).all(|m| m["role"] != "system"),
        "no system turn after the leading block: {msgs_after:?}"
    );
}

/// R615: a note written while the conversation runs refreshes the late tier at the next base
/// rebuild, but the fold that rebuild sends must still speak the bytes the live turn sent: a
/// server-rendered template caches from the first token, so a moved late block re-prefills the
/// whole history cold.
#[test]
fn a_note_written_before_a_fold_does_not_change_the_fold_requests_late_tier() {
    let own = OwnBox::new(
        "r615-note",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let dir = Scratch::new("r615-note");
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "note-one: the first generation\n",
    )
    .unwrap();
    let origin = a_props_stub();
    let (mut h, rec) = open_session(
        dir.path(),
        "s-r615-note",
        &dir.path().join("scratch"),
        own.providers(),
    );
    assert!(
        h.late_system().contains("note-one"),
        "the fixture must carry the note it wrote in its late tier: {}",
        h.late_system()
    );
    h.submit_operator("first").expect("the turn answers");
    let live = rec.asked().remove(0);
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "note-two: a later generation\n",
    )
    .unwrap();
    h.compact().expect("the fold lands");
    let fold = rec.asked().pop().expect("the fold was asked");
    let provider = a_server_templated_door(&origin);
    assert_eq!(
        provider.mid_system(),
        letibot_provider::MidSystem::AsUser,
        "the fixture door takes its system rows as user turns"
    );
    let (_, msgs_live) = built(&provider, &live);
    let (_, msgs_fold) = built(&provider, &fold);
    assert!(
        msgs_fold.len() > msgs_live.len(),
        "the fold appends its instruction: live {msgs_live:?} fold {msgs_fold:?}"
    );
    let head = serde_json::to_string(&msgs_fold[..msgs_live.len()]).expect("json");
    let want = serde_json::to_string(&msgs_live).expect("json");
    assert_eq!(
        head, want,
        "the fold's messages must begin with the live turn's exact bytes, late tier included"
    );
    let instruction = msgs_fold
        .last()
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    assert!(
        instruction.contains("this record stands in for"),
        "the fold ends with its own instruction: {instruction:?}"
    );
    assert!(
        h.late_system().contains("note-two"),
        "the note is folded into the late tier for the turns after the fold: {}",
        h.late_system()
    );
}

/// R615: the half-summary overrun fold, with a tool result in its slice. Its request is a scratch
/// session, and it must still send the live conversation's own bytes up to where the slice ends:
/// the same late tier, and tool result bodies verbatim rather than the stubs `evict::reduce`
/// writes for the recall map.
#[test]
fn a_half_fold_with_tool_results_sends_the_live_bytes_before_its_instruction() {
    let own = OwnBox::new(
        "r615-sliced",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let dir = Scratch::new("r615-sliced");
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "note-one: the first generation\n",
    )
    .unwrap();
    let origin = a_props_stub();
    let (mut h, rec) = open_session(
        dir.path(),
        "s-r615-sliced",
        &dir.path().join("scratch"),
        own.providers(),
    );
    let body = "y".repeat(800);
    let rows = vec![
        TranscriptItem::User {
            speaker: letibot_transcript::Speaker::Operator,
            parts: vec![letibot_transcript::UserPart::Text {
                text: "first".into(),
            }],
        },
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: r#"{"path":"a.rs"}"#.into(),
            }],
            truncated: false,
        },
        TranscriptItem::ToolResult {
            call_id: "c1".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: body,
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
    ];
    h.session
        .append_items(&h.engine, &rows, &mut letibot_turn::events::NullSink)
        .expect("the rows append");
    h.submit_operator("continue").expect("the turn answers");
    let live = rec.asked().pop().expect("the live turn was asked");
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "note-two: a later generation\n",
    )
    .unwrap();
    h.compact_with(crate::wall::Fold::Sliced)
        .expect("the fold lands");
    let fold = rec.asked().pop().expect("the fold was asked");
    let provider = a_server_templated_door(&origin);
    assert_eq!(
        provider.mid_system(),
        letibot_provider::MidSystem::AsUser,
        "the fixture door takes its system rows as user turns"
    );
    let (_, msgs_live) = built(&provider, &live);
    let (_, msgs_fold) = built(&provider, &fold);
    let kept = msgs_fold.len() - 1;
    assert!(
        kept > 2,
        "the fold carries the conversation under its late tier: {msgs_fold:?}"
    );
    let shared = kept.min(msgs_live.len());
    let head = serde_json::to_string(&msgs_fold[..shared]).expect("json");
    let want = serde_json::to_string(&msgs_live[..shared]).expect("json");
    if head != want {
        for i in 0..shared {
            let a = serde_json::to_string(&msgs_live[i]).unwrap();
            let b = serde_json::to_string(&msgs_fold[i]).unwrap();
            if a != b {
                let at = a
                    .bytes()
                    .zip(b.bytes())
                    .position(|(x, y)| x != y)
                    .unwrap_or(a.len().min(b.len()));
                eprintln!("first differing message {i}:");
                eprintln!(
                    " live {:?}",
                    &a[at.saturating_sub(80)..a.len().min(at + 200)]
                );
                eprintln!(
                    " fold {:?}",
                    &b[at.saturating_sub(80)..b.len().min(at + 200)]
                );
                break;
            }
        }
    }
    assert_eq!(
        head, want,
        "every message the fold shares with the live turn must be the live turn's own bytes"
    );
    let instruction = msgs_fold
        .last()
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    assert!(
        instruction.contains("this record stands in for"),
        "the fold ends with its own instruction: {instruction:?}"
    );
}

/// R615: a note written between two turns of one session must not rewrite the first user turn: the
/// server-rendered template caches the conversation from the end of the preamble, so a moved late
/// block re-prefills every token of history behind it. The note waits for the next base rebuild.
#[test]
fn a_note_written_between_two_turns_leaves_the_first_user_turn_alone() {
    let own = OwnBox::new(
        "r615-turns",
        "# The fixture's own providers.toml. Nothing here is the operator's file.\n",
    );
    let dir = Scratch::new("r615-turns");
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "note-one: the first generation\n",
    )
    .unwrap();
    let origin = a_props_stub();
    let (mut h, rec) = open_session(
        dir.path(),
        "s-r615-turns",
        &dir.path().join("scratch"),
        own.providers(),
    );
    h.submit_operator("first").expect("the first turn answers");
    let first = rec.asked().remove(0);
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "note-two: a later generation\n",
    )
    .unwrap();
    h.submit_operator("second")
        .expect("the second turn answers");
    let second = rec.asked().remove(0);
    let provider = a_server_templated_door(&origin);
    let (_, msgs_first) = built(&provider, &first);
    let (_, msgs_second) = built(&provider, &second);
    assert_eq!(
        msgs_first[1], msgs_second[1],
        "the first user turn must be byte-identical across two turns of one session"
    );
    assert_eq!(first.system, second.system);
    assert!(
        h.late_system().contains("note-one") && !h.late_system().contains("note-two"),
        "the late tier in force is still the one the conversation speaks: {}",
        h.late_system()
    );
}

fn body_of(provider: &letibot_provider::OpenAiProvider, asked: &Asked) -> serde_json::Value {
    let req = letibot_backend::TurnRequest {
        system: &asked.system,
        tools_json: &asked.tools_json,
        items: &asked.items,
        tail: &[],
        max_output_tokens: None,
        thinking: None,
        json: false,
    };
    provider.body(&req).expect("the body builds")
}

/// The template this box ships for DeepSeek V4.1 Flash is the DSML dialect, and the door built for
/// it reads its replies as such: the block the model is told to write is a call this harness has to
/// read back, not an answer to show a person. The name alone is not enough here — a door may call
/// the same model `ds-v4.1` — which is why the template is the second signal.
#[test]
fn the_shipped_deepseek_template_is_the_dsml_dialect() {
    use letibot_provider::dialect::{Markup, markup, template_is_dsml};
    assert!(template_is_dsml(DEEPSEEK), "the fixture writes the marker");
    assert_eq!(markup("ds-v4.1", Some(DEEPSEEK)), Markup::Dsml);
    // And the same door's template says nothing about a model that writes no such block.
    assert_eq!(markup("glm-5.3-flash", None), Markup::Plain);
}
