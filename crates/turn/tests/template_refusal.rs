//! A door whose own chat template refuses a system message after the conversation has started,
//! driven through the REAL chat-completions client: the summary turn's instruction is a
//! `TranscriptItem::System`, the daemon appends it rather than rewriting message 0, and whether it
//! may go as a `{"role": "system"}` turn is the DOOR's fact.
//!
//! Measured on lab2x1 before this: llama-server with Qwen's template answered the summary request
//! (355 messages, `[0]` the system prompt, the instruction appended at the end) with a `500 Jinja
//! Exception: System message must be at the beginning`, and the ladder spent six calls in 32 s on
//! a render that could not change.
//!
//! The stub here is that server: it raises when any message but the first is a `system` turn, and
//! answers a summary otherwise. What is asserted is the ROLES the door received, not the code path
//! that decided them.

mod support {
    pub mod canned;
    pub mod chatml;
}

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, OnceLock};

use letibot_backend::BackendCaps;
use letibot_dialect::StablePrefix;
use letibot_tokencore::Vocab;
use letibot_transcript::{SystemOrigin, TranscriptItem, UserPart};
use letibot_turn::{Endpoint, RecordingSink, Session, TurnEngine, TurnFailure};

use support::canned::Canned;
use support::chatml::{ChatMlParser, ChatMlRenderer};

/// Qwen's own words, from `template/qwen3.8-flash-next.jinja`: the template raises this for any
/// message after the first whose role is `system` or `developer`.
const QWEN_RAISES: &str = "Jinja Exception: System message must be at the beginning";

/// A chat template that refuses a later system message, as the server reports it on `/props`.
const QWEN_TEMPLATE: &str = "{%- for message in messages %}\n\
     {%- if loop.index0 >= num_sys %}\n\
     {%- if message.role == \"system\" or message.role == \"developer\" %}\n\
     {{- raise_exception('System message must be at the beginning.') }}\n\
     {%- endif %}\n\
     {%- endif %}\n\
     {%- endfor %}";

fn vocab() -> Arc<Vocab> {
    static VOCAB: OnceLock<Arc<Vocab>> = OnceLock::new();
    VOCAB
        .get_or_init(|| {
            let p = letibot_tokencore::apparatus::gguf_path();
            assert!(p.is_file(), "no vocabulary GGUF at {}", p.display());
            Arc::new(letibot_llama::load(&p).expect("the vocabulary must load"))
        })
        .clone()
}

/// One session at a time: the engine's clock and the stub's port are process-wide, and a test that
/// ran beside this one would answer its requests.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn skip_without_apparatus() -> bool {
    let Some(_) = letibot_llama::apparatus::present_gguf() else {
        eprintln!(
            "SKIPPED: no vocabulary GGUF, so the engine cannot open a session. THIS IS NOT A PASS."
        );
        return true;
    };
    false
}

// ---------------------------------------------------------------------------
// The stub: a chat-completions door that renders with Qwen's rule
// ---------------------------------------------------------------------------

/// What the stub answers one POST with.
#[derive(Clone)]
enum Answer {
    /// The 500 a template-rendering server sends when the conversation's shape is refused.
    Raises(String),
    /// A summary for a conversation this template can render - and the raise when it cannot, which
    /// is the whole of what Qwen's rule is.
    SummaryIfRendered(String),
    /// A summary whatever the shape: a door that takes a system turn mid-conversation.
    Summary(String),
}

/// What the stub actually sends, after the template's rule has been applied to the shape.
enum Sent {
    Raise(String),
    Stream(String),
}

/// The template's whole rule: a raise when the conversation cannot be rendered, a summary when it
/// can. `SummaryIfRendered` is a server that renders - it refuses a later system message the way
/// Qwen's template does - and `Summary` is a door that takes one wherever it sits.
fn decide(answer: &Answer, later_system: bool) -> Sent {
    match answer {
        Answer::Raises(said) => Sent::Raise(said.clone()),
        Answer::SummaryIfRendered(_) if later_system => Sent::Raise(QWEN_RAISES.to_string()),
        Answer::SummaryIfRendered(text) | Answer::Summary(text) => Sent::Stream(text.clone()),
    }
}

/// A loopback llama-server shape: `/props` reports a chat template, and `/v1/chat/completions`
/// either raises on a later system message or streams a summary.
struct TemplateDoor {
    url: String,
    posts: Arc<Mutex<Vec<serde_json::Value>>>,
    _handle: std::thread::JoinHandle<()>,
}

impl TemplateDoor {
    /// `answers` is what each POST is answered with, in order; the last one repeats. `template` is
    /// what `/props` says a request is rendered with - `None` is a server that reports nothing.
    fn serve(answers: Vec<Answer>, template: Option<&'static str>) -> TemplateDoor {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind an ephemeral port");
        let addr = listener.local_addr().unwrap();
        let posts: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let kept = posts.clone();
        let handle = std::thread::spawn(move || {
            for (n, conn) in listener.incoming().enumerate() {
                let Ok(mut conn) = conn else { return };
                let mut reader = BufReader::new(conn.try_clone().unwrap());
                let mut line = String::new();
                let mut length = 0usize;
                let mut request_line = String::new();
                let mut first = true;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end().to_ascii_lowercase();
                    if first {
                        request_line = trimmed.clone();
                        first = false;
                    }
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some(v) = trimmed.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; length];
                let _ = reader.read_exact(&mut body);
                // A GET is the door asking its server a question, never a turn: `/props` is the
                // chat template, and anything else (a poll for progress) is not there.
                if request_line.starts_with("get ") {
                    match (request_line.contains("/props"), template) {
                        (true, Some(t)) => {
                            let said =
                                serde_json::json!({"model_path": "/m.gguf", "chat_template": t});
                            let _ = write!(
                                conn,
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                                 Content-Length: {}\r\nConnection: close\r\n\r\n{said}",
                                said.to_string().len()
                            );
                        }
                        _ => {
                            let _ = write!(
                                conn,
                                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\
                                 Connection: close\r\n\r\n"
                            );
                        }
                    }
                    continue;
                }
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                kept.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(body.clone());
                // The rule Qwen's template enforces, enforced here: a role of `system` after the
                // first message is what the renderer raises on.
                let later_system = body["messages"]
                    .as_array()
                    .map(|m| {
                        m.iter()
                            .skip(1)
                            .any(|r| r["role"] == "system" || r["role"] == "developer")
                    })
                    .unwrap_or(false);
                let answer = answers.get(n).unwrap_or_else(|| {
                    answers.last().expect("the stub was given no answer at all")
                });
                match decide(answer, later_system) {
                    Sent::Raise(said) => {
                        let body = serde_json::json!({
                            "error": {"code": 500, "message": said, "type": "server_error"}
                        });
                        let _ = write!(
                            conn,
                            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.to_string().len()
                        );
                    }
                    Sent::Stream(text) => {
                        let sse = format!(
                            "data: {}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\
                             \"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n",
                            serde_json::json!({"choices": [{"index": 0, "delta": {"content": text}}]})
                        );
                        let _ = write!(
                            conn,
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                            sse.len()
                        );
                    }
                }
                let _ = conn.flush();
            }
        });
        TemplateDoor {
            url: format!("http://{addr}/v1/chat/completions"),
            posts,
            _handle: handle,
        }
    }

    /// Every chat-completions body the stub was sent, in order.
    fn bodies(&self) -> Vec<serde_json::Value> {
        self.posts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn count(&self) -> usize {
        self.bodies().len()
    }

    /// The roles of the last request's messages, in order.
    fn roles(&self) -> Vec<String> {
        let bodies = self.bodies();
        let last = bodies.last().expect("no request reached the stub");
        last["messages"]
            .as_array()
            .expect("a request with no messages")
            .iter()
            .map(|m| m["role"].as_str().unwrap_or("?").to_string())
            .collect()
    }
}

// ---------------------------------------------------------------------------
// The door and the session
// ---------------------------------------------------------------------------

/// A `[provider.<name>]` entry for the stub, as a door this box reads: `hosting = "self"` is the
/// shape the report was on, and it is what makes the door ask its own `/props`.
fn a_door(name: &str, url: &str, self_hosted: bool) -> &'static letibot_provider::Preset {
    a_door_with(name, url, self_hosted, None)
}

/// The same door with `mid_system` written in the file, which is what the operator's own answer
/// looks like - and what `build_provider` hands the client as `with_mid_system`.
fn a_door_with(
    name: &str,
    url: &str,
    self_hosted: bool,
    mid: Option<&str>,
) -> &'static letibot_provider::Preset {
    let dir = std::env::temp_dir().join(format!(
        "letibot-template-door-{}-{name}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("providers.toml");
    let hosting = if self_hosted {
        "hosting = \"self\"\n"
    } else {
        ""
    };
    let mid = mid
        .map(|m| format!("mid_system = \"{m}\"\n"))
        .unwrap_or_default();
    std::fs::write(
        &file,
        format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\n\
             model = \"qwen\"\n{hosting}{mid}"
        ),
    )
    .unwrap();
    let preset = letibot_provider::registry::lookup(name, Some(&file))
        .unwrap_or_else(|e| panic!("the door entry was refused: {e}"));
    assert_eq!(preset.name, name);
    preset
}

/// The door as the daemon builds it: `build_provider`'s three facts that matter here are the
/// preset, `hosting = "self"` and whatever `mid_system` the file said (nothing, in these tests),
/// and the notes sink is where a fact the door learns reaches a person.
/// The `providers.toml` the door was written to, for the one read that happens by name.
fn door_file(preset: &letibot_provider::Preset) -> std::path::PathBuf {
    std::env::temp_dir()
        .join(format!(
            "letibot-template-door-{}-{}",
            std::process::id(),
            preset.name
        ))
        .join("providers.toml")
}

fn provider(
    preset: &'static letibot_provider::Preset,
    url: &str,
    self_hosted: bool,
    notes: &Recorded,
) -> letibot_provider::OpenAiProvider {
    let heard = notes.0.clone();
    let creds = letibot_provider::Credentials {
        key: "sk-test".into(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(url.into()),
    };
    // What `build_provider` reads: the file's own answer, by the door's name.
    let said = letibot_provider::registry::mid_system(preset.name, Some(&door_file(preset)));
    let p = letibot_provider::OpenAiProvider::new(preset, Some("qwen"), creds)
        .with_self_hosted(self_hosted)
        .with_mid_system(said);
    p.with_notes(Arc::new(
        move |heard_kind: letibot_provider::openai::Heard, said: String| {
            heard
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((heard_kind, said));
        },
    ))
}

/// What the provider told a person, and with which fact.
#[derive(Default, Clone)]
struct Recorded(Arc<Mutex<Vec<(letibot_provider::openai::Heard, String)>>>);

impl Recorded {
    fn mid_system(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(h, _)| *h == letibot_provider::openai::Heard::MidSystem)
            .map(|(_, s)| s.clone())
            .collect()
    }
}

fn engine(endpoint: Endpoint) -> TurnEngine {
    TurnEngine::new(
        vocab(),
        Arc::new(ChatMlRenderer::default()),
        Arc::new(ChatMlParser),
        endpoint,
        BackendCaps::OWN_SERVER,
        "canned",
        serde_json::json!({}),
    )
    .expect("the fixture dialect resolves against Qwen's vocabulary")
}

fn session(engine: &TurnEngine, tag: &str) -> Session {
    engine
        .open(
            tag,
            &StablePrefix {
                system: "be terse".into(),
                tools_json: vec![],
            },
        )
        .unwrap()
}

fn user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn assistant(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: vec![],
        truncated: false,
    }
}

/// A `/models` switch's or a restart's system update, MID-conversation: the item the daemon
/// appends rather than rewriting message 0, and the shape the summary turn's instruction is.
fn an_update(text: &str) -> TranscriptItem {
    TranscriptItem::System {
        text: text.into(),
        origin: SystemOrigin::Update,
    }
}

/// A compaction over `session` answered by `backend`. `ladder` is the caller's policy, because
/// what a refusal costs is half of what these tests are about.
fn compact(
    engine: &mut TurnEngine,
    session: &mut Session,
    backend: &dyn letibot_backend::MessagesBackend,
    ladder: &mut letibot_http::retry::Ladder,
) -> Result<String, TurnFailure> {
    let tools: Vec<String> = Vec::new();
    let mut sink = RecordingSink::new();
    let answerer = letibot_turn::compaction::Answerer::Provider {
        backend,
        system: "be terse",
        tools_json: &tools,
    };
    let outcome =
        letibot_turn::run_compaction(engine, session, &mut sink, &answerer, ladder, None)?;
    Ok(outcome.summary)
}

fn standard() -> letibot_http::retry::Ladder {
    letibot_http::retry::Ladder::new(letibot_http::retry::Policy::standard())
}

/// An idle local server: the engine is opened against one, and with a provider answering the
/// summary nothing is ever sent to it.
fn idle() -> Canned {
    Canned::serve(Vec::new(), 0)
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// (a) The door the report was on: a self-hosted chat-completions door whose `/props` reports a
/// template that raises on a later system message. It resolves to `as_user` from the template
/// alone - no refusal needed - and the summary turn lands, with exactly ONE system message in the
/// request, at the head.
#[test]
fn a_qwen_template_door_resolves_to_as_user_and_the_summary_lands() {
    if skip_without_apparatus() {
        return;
    }
    let _lock = serial();
    let door = TemplateDoor::serve(
        vec![Answer::SummaryIfRendered(
            "## Objective\n\nthe fold landed\n".to_string(),
        )],
        Some(QWEN_TEMPLATE),
    );
    let preset = a_door("tmpl-qwen-stub", &door.url, true);
    let notes = Recorded::default();
    let backend = provider(preset, &door.url, true, &notes);
    assert_eq!(
        letibot_provider::MidSystem::AsUser,
        backend.mid_system(),
        "the door's own /props template does not say what it refuses"
    );

    let idle = idle();
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "template-qwen");
    let mut sink = RecordingSink::new();
    session
        .append_items(
            &engine,
            &[user("read the notes"), assistant("read")],
            &mut sink,
        )
        .unwrap();
    // The system update the conversation already carries, before the summary is asked for.
    session
        .append_items(&engine, &[an_update("now in Russian")], &mut sink)
        .unwrap();

    let summary = compact(&mut engine, &mut session, &backend, &mut standard()).expect(
        "the summary turn must land on a door that takes a later system item as a user turn",
    );
    assert_eq!(summary, "## Objective\n\nthe fold landed\n");
    let roles = door.roles();
    assert_eq!(
        roles.iter().filter(|r| *r == "system").count(),
        1,
        "a system message after the head reached a template that raises on one: {roles:?}"
    );
    assert_eq!(roles.first().map(String::as_str), Some("system"));
    // The instruction is there, as a user turn - the words are not lost, the ROLE is what changed.
    let bodies = door.bodies();
    let last = bodies.last().expect("a body");
    let texts: Vec<&str> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("now in Russian")),
        "the update was dropped: {texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Write the record in exactly these sections")),
        "the summary instruction was dropped or went out as a system turn: {texts:?}"
    );
    // Nothing was said to the operator: the template answered the question before it was burned.
    assert!(notes.mid_system().is_empty(), "{:?}", notes.mid_system());
}

/// (b) An OpenAI-shaped door keeps what it has always sent: the summary instruction as a `system`
/// turn after the conversation. The rule is the door's KIND and not the report's one provider.
#[test]
fn an_openai_shaped_door_keeps_a_system_turn_mid_conversation() {
    if skip_without_apparatus() {
        return;
    }
    let _lock = serial();
    let door = TemplateDoor::serve(
        vec![Answer::Summary(
            "## Objective\n\nthe fold landed\n".to_string(),
        )],
        None,
    );
    let preset = a_door("tmpl-openai-stub", &door.url, false);
    let notes = Recorded::default();
    let backend = provider(preset, &door.url, false, &notes);
    assert_eq!(
        letibot_provider::MidSystem::Native,
        backend.mid_system(),
        "a chat-completions door's default is what it has always sent"
    );

    let idle = idle();
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "template-openai");
    let mut sink = RecordingSink::new();
    session
        .append_items(
            &engine,
            &[user("read the notes"), assistant("read")],
            &mut sink,
        )
        .unwrap();
    session
        .append_items(&engine, &[an_update("now in Russian")], &mut sink)
        .unwrap();
    compact(&mut engine, &mut session, &backend, &mut standard()).expect("the summary turn");

    let roles = door.roles();
    assert_eq!(
        roles.iter().filter(|r| *r == "system").count(),
        2,
        "the door that takes a system turn mid-conversation was sent one shape too few: {roles:?}"
    );
    assert_eq!(roles.first().map(String::as_str), Some("system"));
    // The update, in the middle of the list where a template would raise on it.
    assert_eq!(
        roles.get(3).map(String::as_str),
        Some("system"),
        "{roles:?}"
    );
    // And the instruction, which the item walk put LAST: a request may not END on a system
    // message on any transport (`trailing_system_becomes_user`), so that one is a user turn here -
    // which is why the shape that raised on lab2x1 was the one with rows after the instruction.
    assert_eq!(roles.last().map(String::as_str), Some("user"), "{roles:?}");
}

/// The brief's third case: a request that IS refused is refused in ONE call, and the failure
/// carries the server's own sentence. Six calls in 32 s on a render that cannot change is the
/// defect, and the ladder is at its standard length here - the policy, not the test, refuses.
#[test]
fn a_template_refusal_costs_one_request_and_keeps_the_servers_words() {
    if skip_without_apparatus() {
        return;
    }
    let _lock = serial();
    let door = TemplateDoor::serve(vec![Answer::Raises(QWEN_RAISES.to_string())], None);
    let preset = a_door("tmpl-broken-stub", &door.url, false);
    let notes = Recorded::default();
    let backend = provider(preset, &door.url, false, &notes);

    let idle = idle();
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "template-refused");
    let mut sink = RecordingSink::new();
    session
        .append_items(
            &engine,
            &[user("read the notes"), assistant("read")],
            &mut sink,
        )
        .unwrap();

    let mut ladder = standard();
    assert_eq!(
        ladder.policy().retries(),
        letibot_http::retry::STANDARD_RETRIES,
        "the ladder is at its normal length, or this test proves nothing"
    );
    let failed = compact(&mut engine, &mut session, &backend, &mut ladder)
        .expect_err("a template exception is a refusal, not a turn");
    assert_eq!(
        door.count(),
        1,
        "a deterministic refusal was sent {} times",
        door.count()
    );
    assert_eq!(ladder.attempts(), 1);
    let said = failed.to_string();
    assert!(
        said.contains("System message must be at the beginning"),
        "the failure does not carry the server's words: {said}"
    );
    assert!(said.contains("500"), "{said}");
}

/// The brief's second case, on the same wiring: a plain 500 is still the server having a bad
/// minute, and the ladder takes the round again.
#[test]
fn a_plain_500_is_still_retried() {
    if skip_without_apparatus() {
        return;
    }
    let _lock = serial();
    let door = TemplateDoor::serve(
        vec![
            Answer::Raises("internal server error".to_string()),
            Answer::Summary("## Objective\n\nthe fold landed on the second try\n".to_string()),
        ],
        None,
    );
    let preset = a_door("tmpl-flaky-stub", &door.url, false);
    let notes = Recorded::default();
    let backend = provider(preset, &door.url, false, &notes);

    let idle = idle();
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "template-flaky");
    let mut sink = RecordingSink::new();
    session
        .append_items(&engine, &[user("read the notes")], &mut sink)
        .unwrap();

    let mut ladder = letibot_http::retry::Ladder::new(letibot_http::retry::Policy::new(1));
    let summary = compact(&mut engine, &mut session, &backend, &mut ladder)
        .expect("the second call answered");
    assert_eq!(
        summary,
        "## Objective\n\nthe fold landed on the second try\n"
    );
    assert_eq!(door.count(), 2, "a plain 500 was not retried");
    assert_eq!(ladder.attempts(), 1, "one call failed and one was retried");
}

/// (d) A door that is NOT asked its template - a metered chat door - learns from the refusal
/// instead: one call, ONE warning in the server's words, and the next turn on that door in the
/// same daemon sends a later system item as a user turn.
#[test]
fn a_refusal_flips_the_door_and_is_said_once() {
    if skip_without_apparatus() {
        return;
    }
    let _lock = serial();
    let door = TemplateDoor::serve(
        vec![
            Answer::Raises(QWEN_RAISES.to_string()),
            Answer::Summary("## Objective\n\nthe fold landed after the flip\n".to_string()),
        ],
        None,
    );
    let preset = a_door("tmpl-flip-stub", &door.url, false);
    let notes = Recorded::default();

    // The first turn meets the refusal.
    {
        let backend = provider(preset, &door.url, false, &notes);
        let idle = idle();
        let mut engine = engine(idle.endpoint.clone());
        let mut session = session(&engine, "template-flip-1");
        let mut sink = RecordingSink::new();
        session
            .append_items(&engine, &[user("read the notes")], &mut sink)
            .unwrap();
        let mut ladder = standard();
        let failed = compact(&mut engine, &mut session, &backend, &mut ladder)
            .expect_err("the door refused the shape");
        assert!(
            failed
                .to_string()
                .contains("System message must be at the beginning")
        );
    }
    assert_eq!(door.count(), 1, "a deterministic refusal was retried");
    let warned = notes.mid_system();
    assert_eq!(warned.len(), 1, "the flip was said {warned:?}");
    assert!(
        warned[0].contains("System message must be at the beginning"),
        "the warning does not carry the server's words: {}",
        warned[0]
    );
    assert!(
        warned[0].contains("tmpl-flip-stub"),
        "the warning does not name the door: {}",
        warned[0]
    );

    // And the next turn on that door, in the same daemon, is sent the other way.
    let backend = provider(preset, &door.url, false, &notes);
    assert_eq!(
        letibot_provider::MidSystem::AsUser,
        backend.mid_system(),
        "the door did not keep what it learned"
    );
    let idle = idle();
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "template-flip-2");
    let mut sink = RecordingSink::new();
    session
        .append_items(
            &engine,
            &[user("read the notes"), assistant("read")],
            &mut sink,
        )
        .unwrap();
    session
        .append_items(&engine, &[an_update("now in Russian")], &mut sink)
        .unwrap();
    let summary = compact(&mut engine, &mut session, &backend, &mut standard())
        .expect("the next turn on the flipped door");
    assert_eq!(summary, "## Objective\n\nthe fold landed after the flip\n");
    assert_eq!(
        door.roles().iter().filter(|r| *r == "system").count(),
        1,
        "the flipped door was sent a later system message again: {:?}",
        door.roles()
    );
    assert_eq!(
        notes.mid_system().len(),
        1,
        "the same fact was said twice: {:?}",
        notes.mid_system()
    );
    assert_eq!(door.count(), 2, "the second turn took more than one call");
}

/// (c) The file's own answer wins over the protocol's default, and a door that says `as_user` and
/// is NOT one we host is not asked anything: the setting is the operator's, not a guess.
#[test]
fn the_file_says_which_shape_a_door_takes() {
    if skip_without_apparatus() {
        return;
    }
    let _lock = serial();
    let door = TemplateDoor::serve(
        vec![Answer::Summary(
            "## Objective\n\nthe file said as_user\n".to_string(),
        )],
        None,
    );
    let preset = a_door_with("tmpl-stated-stub", &door.url, false, Some("as_user"));
    let notes = Recorded::default();
    let backend = provider(preset, &door.url, false, &notes);
    assert_eq!(
        backend.mid_system(),
        letibot_provider::MidSystem::AsUser,
        "the file's mid_system did not reach the door"
    );

    let idle = idle();
    let mut engine = engine(idle.endpoint.clone());
    let mut session = session(&engine, "template-stated");
    let mut sink = RecordingSink::new();
    session
        .append_items(
            &engine,
            &[user("read the notes"), assistant("read")],
            &mut sink,
        )
        .unwrap();
    session
        .append_items(&engine, &[an_update("now in Russian")], &mut sink)
        .unwrap();
    let summary = compact(&mut engine, &mut session, &backend, &mut standard())
        .expect("a door the file called as_user");
    assert_eq!(summary, "## Objective\n\nthe file said as_user\n");
    let roles = door.roles();
    assert_eq!(
        roles.iter().filter(|r| *r == "system").count(),
        1,
        "the file's as_user was ignored: {roles:?}"
    );
    assert_eq!(door.count(), 1, "the summary took more than one call");
}
