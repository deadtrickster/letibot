//! A fold, a summarising re-seat or any other request the daemon sends "as one more
//! message" must reuse the cached turn's bytes up to the end of the conversation. The session-
//! volatile (tier-3) block sits after the shared prefix and its tool schemas, so a request that
//! drops it diverges right there and re-prefills almost the whole conversation.

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A scratch directory that removes itself. It holds the env lock: an open reads `HOME`, and a
/// test that points `HOME` at its own tree must not change it under this one.
struct Scratch {
    path: std::path::PathBuf,
    _env: letibot_testenv::EnvGuard,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let env = letibot_testenv::EnvGuard::lock();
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
        Scratch { path: p, _env: env }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The config every fixture below opens on: the byte vocabulary (no model file is read), the
/// daemon's own session on a scratch store, and no retry ladders a test could sit in.
fn a_config(dir: &std::path::Path, id: &str) -> Config {
    let mut cfg = Config::for_this_box(dir);
    at_always_ask(&mut cfg);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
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
    cfg.store = Some(dir.join("sessions.db"));
    cfg.logs_root = Some(dir.join("logs"));
    let notes = dir.join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    cfg.notes_home = Some(notes);
    cfg
}

// ── the provider half: the chat-completions message list ────────────────────────────────────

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

/// The chat-completions message list the real `OpenAiProvider` builds from a `TurnRequest`.
fn chat_messages(a: &Asked) -> Vec<serde_json::Value> {
    letibot_provider::messages::convert_with_tail(
        &a.system,
        letibot_provider::MidSystem::Native,
        &a.items,
        &[],
        false,
        letibot_provider::messages::Senses::of(letibot_provider::messages::Eyes::TextOnly("test")),
        letibot_provider::messages::Withheld::nothing(),
        letibot_provider::budget::Budget::NONE,
    )
}

/// A `providers.toml` entry for a door the operator runs: self-hosted, so the ordinary fold
/// stays on the session instead of cutting its history in half.
fn a_self_hosted_door(dir: &std::path::Path) -> std::path::PathBuf {
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[provider.fleet]\nprotocol = \"chat-completions\"\n\
         url = \"http://127.0.0.1:9/v1/chat/completions\"\n\
         model = \"fleet-180b\"\nwindow = 262144\nhosting = \"self\"\n",
    )
    .expect("the fixture's providers");
    file
}

#[test]
fn the_fold_request_keeps_the_late_tier_before_the_instruction() {
    let dir = Scratch::new("fold-late-provider");
    let mut cfg = a_config(dir.path(), "fold-late-provider");
    cfg.providers_file = Some(a_self_hosted_door(dir.path()));
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "fleet".into(),
        model: Some("fleet-180b".into()),
        api_key: None,
        thinking: false,
    });
    cfg.context_window = Some(262_144);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let recorder = Recorded::default();
    h.provider = Some(Box::new(recorder.clone()));
    let late = h.late_system().to_string();
    assert!(
        !late.trim().is_empty(),
        "the fixture must carry a tier-3 block: {:?}",
        late
    );

    h.submit_operator("first").expect("the turn answers");
    h.compact().expect("the fold lands");

    let asked = recorder.asked();
    let turn = asked.first().expect("the turn was asked");
    let fold = asked
        .iter()
        .find(|a| {
            a.items.iter().any(|i| {
                matches!(i, TranscriptItem::System { text, .. }
                    if text.contains("this record stands in for"))
            })
        })
        .expect("the fold was asked");

    let turn_messages = chat_messages(turn);
    let fold_messages = chat_messages(fold);
    assert_eq!(
        turn_messages[0]["role"], "system",
        "shared prefix is the first system turn: {turn_messages:?}"
    );
    assert_eq!(
        turn_messages[1]["content"], late,
        "the turn sends the late tier as the second system turn: {turn_messages:?}"
    );
    assert_eq!(
        fold.tools_json, turn.tools_json,
        "the fold carries the same tool schemas as the turn"
    );
    assert!(
        fold_messages.len() > turn_messages.len(),
        "the fold adds its instruction after the turn's messages: turn {turn_messages:?} fold \
         {fold_messages:?}"
    );
    let (turn_head, fold_head) = (
        serde_json::to_string(&turn_messages).expect("json"),
        serde_json::to_string(&fold_messages[..turn_messages.len()]).expect("json"),
    );
    assert_eq!(
        fold_head, turn_head,
        "the fold request diverged from the last turn's request before the fold instruction"
    );
    let instruction = fold_messages
        .last()
        .and_then(|m| m["content"].as_str())
        .unwrap_or_default();
    assert!(
        instruction.contains("this record stands in for"),
        "only the trailing fold instruction may differ: {instruction:?}"
    );
}

// ── the local half: the dialect render of the fold's token prompt ───────────────────────────

fn local_frame(text: &str, id: u32, n_decoded: u64) -> String {
    format!(
        "data: {{\"index\":0,\"content\":{},\"tokens\":[{id}],\"stop\":false,\"id_slot\":3,\
         \"tokens_predicted\":{n_decoded},\"tokens_evaluated\":0}}\n\n",
        serde_json::Value::String(text.into())
    )
}

/// Drain one HTTP request off `s`, returning its body.
fn read_request(s: &mut std::net::TcpStream) -> Vec<u8> {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let mut head_end = None;
    let mut want = 0usize;
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if head_end.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            head_end = Some(at);
            want = acc[..at]
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = String::from_utf8_lossy(line);
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
        }
        if let Some(at) = head_end
            && acc.len() - (at + 4) >= want
        {
            return acc[at + 4..at + 4 + want].to_vec();
        }
    }
    Vec::new()
}

/// The SSE answer to one `/completion`: the vocabulary's own pieces for closing the reasoning
/// block, saying `ok`, and ending the turn.
fn local_sse(vocab: &letibot_tokencore::Vocab, n_prompt: u64) -> String {
    let mut frames = vec![(
        vocab.resolve_control("</think>").expect("a think close"),
        "</think>".to_string(),
    )];
    for id in vocab.tokenize_text("ok").expect("text tokenizes") {
        frames.push((
            id,
            vocab.detokenize(&[id], true).expect("one token decodes"),
        ));
    }
    frames.push((
        vocab.resolve_control("<|im_end|>").expect("a turn end"),
        "<|im_end|>".to_string(),
    ));
    let mut out = format!(
        "data: {{\"index\":0,\"content\":\"\",\"tokens\":[0],\"stop\":false,\"id_slot\":-1,\
         \"tokens_predicted\":0,\"tokens_evaluated\":{n_prompt},\"prompt_progress\":{{\"total\":\
         {n_prompt},\"cache\":0,\"processed\":{n_prompt},\"time_ms\":1}}}}\n\n"
    );
    let n = frames.len() as u64;
    for (k, (id, text)) in frames.iter().enumerate() {
        out.push_str(&local_frame(text, *id, k as u64 + 1));
    }
    out.push_str(&format!(
        "data: {{\"index\":0,\"content\":\"\",\"tokens\":[],\"stop\":true,\"id_slot\":3,\
         \"model\":\"stub\",\"tokens_predicted\":{n},\"tokens_evaluated\":{n_prompt},\
         \"tokens_cached\":0,\"stop_type\":\"eos\",\"stopping_word\":\"\",\"truncated\":false,\
         \"timings\":{{\"cache_n\":0,\"prompt_n\":{n_prompt},\"prompt_ms\":1.0,\"predicted_n\":\
         {n},\"predicted_ms\":1.0,\"draft_n\":0,\"draft_n_accepted\":0}}}}\n\n"
    ));
    out
}

/// A loopback local `/completion` server: records every POST body and answers with a finished
/// turn. `GET`s (a `/props` or `/slots` probe) are refused quietly.
fn a_local_door(
    vocab: Arc<letibot_tokencore::Vocab>,
) -> (letibot_turn::Endpoint, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("the address").port();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { return };
            let body = read_request(&mut s);
            if body.is_empty() {
                let _ = s.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = s.flush();
                continue;
            }
            let text = String::from_utf8_lossy(&body).into_owned();
            let n_prompt = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("prompt").and_then(|p| p.as_array()).map(Vec::len))
                .unwrap_or(0) as u64;
            recorded
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(text);
            let sse = local_sse(&vocab, n_prompt);
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{sse}",
                sse.len()
            );
            let _ = s.flush();
        }
    });
    (letibot_turn::Endpoint::new("127.0.0.1", port), bodies)
}

fn prompt_ids(body: &str) -> Vec<u32> {
    serde_json::from_str::<serde_json::Value>(body)
        .expect("a json body")
        .get("prompt")
        .and_then(|p| p.as_array())
        .expect("a prompt array")
        .iter()
        .map(|v| v.as_u64().expect("a token id") as u32)
        .collect()
}

#[test]
fn the_local_fold_prompt_starts_with_the_turns_tokens() {
    // A local model's turns read token ids, so this half needs a vocabulary - a GGUF read with
    // `vocab_only = true`, no weights. The box's own when it has one.
    let Some(gguf) = crate::vocab_gguf() else {
        return;
    };
    let dir = Scratch::new("fold-late-local");
    let mut cfg = a_config(dir.path(), "fold-late-local");
    cfg.vocab_gguf = Some(gguf);
    // A window well past prefix and instructions leaves the sliced fold one pass over the whole
    // conversation.
    cfg.context_window = Some(500_000);
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    let (endpoint, bodies) = a_local_door(parts.vocab.clone());
    cfg.endpoint = endpoint;
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    assert!(
        !h.session.late_tokens().is_empty(),
        "the fixture declares a tier 3: {:?}",
        h.late_system()
    );

    // The conversation a local turn sends: shared prefix, late tier, every committed row. A
    // turn's own row is streamed ids, not a re-render, so the row here is appended rather than
    // generated - the prompt is the same expression `run_turn` builds.
    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![letibot_transcript::UserPart::Text {
                    text: "first".into(),
                }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the row appends");
    let turn_prompt = h.session.prompt_tokens();
    h.compact_with(crate::wall::Fold::Sliced)
        .expect("the fold lands");

    let sent = bodies.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(sent.len(), 1, "the fold was sent alone: {}", sent.len());
    let fold_prompt = prompt_ids(&sent[0]);
    let shared = fold_prompt
        .iter()
        .zip(turn_prompt.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let around = |p: &[u32]| p[shared.saturating_sub(3)..(shared + 6).min(p.len())].to_vec();
    assert_eq!(
        shared,
        turn_prompt.len(),
        "the fold's prompt diverged from the turn's at token {shared} of {} (fold {} tokens): \
         fold {:?} turn {:?}",
        turn_prompt.len(),
        fold_prompt.len(),
        around(&fold_prompt),
        around(&turn_prompt),
    );
    assert!(
        fold_prompt.len() > turn_prompt.len(),
        "the fold carries the turn's conversation and its instruction: {} vs {}",
        fold_prompt.len(),
        turn_prompt.len()
    );
}

/// An operator `/compact` replaces the prefix the server holds, so the delta-turn chain is
/// dropped and the next turn on the door goes full as `full_after_swap`.
#[test]
fn a_fold_forgets_the_delta_chain() {
    let dir = Scratch::new("fold-delta-chain");
    let mut cfg = a_config(dir.path(), "fold-delta-chain");
    cfg.providers_file = Some(a_self_hosted_door(dir.path()));
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "fleet".into(),
        model: Some("fleet-180b".into()),
        api_key: None,
        thinking: false,
    });
    cfg.context_window = Some(262_144);
    let chain = crate::harness::open::delta_chain_path(&cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    h.provider = Some(Box::new(Recorded::default()));
    h.submit_operator("first").expect("the turn answers");
    std::fs::create_dir_all(chain.parent().unwrap()).unwrap();
    std::fs::write(&chain, "{\"response_id\":\"chatcmpl-1\"}").unwrap();
    h.compact().expect("the fold lands");
    let left = letibot_provider::delta_turns::Chain::at(&chain);
    assert!(
        left.load().is_none(),
        "the fold left the chain at {chain:?}"
    );
    assert!(left.folded(), "the next send is counted as the fold's own");
}
