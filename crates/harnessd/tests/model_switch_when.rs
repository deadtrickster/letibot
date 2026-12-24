//! "When to switch?": `/models NAME` while a turn is in flight, asked through the question door,
//! with three moments, and the two shortcuts the pending line carries. Sessions against loopback
//! stubs through the daemon's socket, nothing mocked above it; the driver is
//! `model_switch_at_turn_end.rs`'s, whose scenario A is the default that must not move. E: `next-round`
//! typed, the next round is the new model's first request. F: `now` typed, one re-ask, nothing kept.
//! G: the card's three choices and the head's answer. H: the two shortcuts promoting a pending
//! default, the promotion said once. I (R421): a PLAIN line while the round is stalled on a server
//! that says nothing cuts the round and lands, answered to the asker; while the turn is progressing
//! the plain line keeps today's wait (H1). One test: `XDG_CONFIG_HOME` is process-global.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::question::QuestionAnswer;
use letibot_sessionlog::registry::Registry;
use letibot_transcript::TranscriptItem;

mod support;

/// The answer the new model streams. A marker, so the row can be found.
const ANSWER: &str = "the-round-went-through";

/// The first prompt. Nothing tool-shaped in it: where a round is sent is this file's subject.
const PROMPT: &str = "say hello";

/// The file a tool round reads, so the turn has a real tool-call round between two model calls.
const TOOL_FILE: &str = "notes.txt";

/// The model every scenario starts on, and the one it moves to.
const HERE: &str = "deepseek";
const LATER: &str = "glm-coding";
const THERE: &str = "glm/glm-4.6";

/// How many slow ticks a streaming round dribbles out before its end, and the gap between them:
/// the window the operator's line is typed in, long enough that the card's answer comes back inside
/// the round it is answered in, and short enough that five sessions finish. It was twelve (1.8 s),
/// which is a window only on an idle box: the card is posed at a round boundary (R500's door), so
/// the answer has to land inside the round that goes out after it, or the switch stands one boundary
/// later than this file asserts. Forty ticks is six seconds: still one operator's glance at a card,
/// and no longer a measurement of what else the box was doing.
const TICKS: usize = 40;
const TICK_MS: u64 = 150;

// ---------------------------------------------------------------------------
// The two stubs
// ---------------------------------------------------------------------------

/// One loopback model, plus every request body it was sent. `Clone` shares the recorder.
#[derive(Clone)]
struct Model {
    port: u16,
    bodies: Arc<Mutex<Vec<String>>>,
    seen: Arc<AtomicU64>,
}

impl Model {
    /// The requests that were a chat completion: a body-less request is the usage poll's GET,
    /// which is not a round and spends no slot of the script.
    fn count(&self) -> usize {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|b| !b.is_empty())
            .count()
    }

    fn sent(&self) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|b| !b.is_empty())
            .cloned()
            .collect()
    }

    /// Back to the state a new daemon finds: no requests recorded, and the next one is the first.
    fn forget(&self) {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.seen.store(0, Ordering::SeqCst);
    }
}

/// What a stub does with one request, from `model`'s script - the nth request gets the nth
/// entry, and the last entry repeats for ever.
#[derive(Clone, Copy)]
enum Act {
    /// A `read` tool call at once: a round that runs a real tool and asks the model again.
    ToolCall,
    /// [`TICKS`] slow text ticks, then the same tool call: the operator's window, closed by a
    /// round that goes on.
    TicksThenTool,
    /// One text answer, all at once.
    Answer,
}

/// A loopback model with a script - see [`Act`].
fn model(script: &'static [Act]) -> Model {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<String>>> = Default::default();
    let seen = bodies.clone();
    let n: Arc<AtomicU64> = Default::default();
    let counter = n.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let body = read_request(&mut s);
            seen.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(body.clone());
            // A request with no body is not a round: the usage poll's GET. It spends no slot.
            if body.is_empty() {
                let _ = write!(
                    s,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.flush();
                continue;
            }
            let at = counter.fetch_add(1, Ordering::SeqCst) as usize;
            let act = script[at.min(script.len() - 1)];
            let (head, payload, slow) = match act {
                Act::ToolCall => (
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n",
                    format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_{at}\",\
                         \"function\":{{\"name\":\"read\",\"arguments\":\"{{\\\"path\\\":\\\"{TOOL_FILE}\\\"}}\"}}}}]}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                         data: [DONE]\n\n"
                    ),
                    false,
                ),
                Act::TicksThenTool => {
                    let mut payload = String::new();
                    for i in 0..TICKS {
                        payload.push_str(&format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"content\":\" tick {at}-{i}\"}}}}]}}\n\n"
                        ));
                    }
                    payload.push_str(&format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_{at}\",\
                         \"function\":{{\"name\":\"read\",\"arguments\":\"{{\\\"path\\\":\\\"{TOOL_FILE}\\\"}}\"}}}}]}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                         data: [DONE]\n\n"
                    ));
                    (
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n",
                        payload,
                        true,
                    )
                }
                Act::Answer => (
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n",
                    format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
                         data: [DONE]\n\n"
                    ),
                    false,
                ),
            };
            let _ = write!(s, "{head}Content-Length: {}\r\n\r\n", payload.len());
            let _ = s.flush();
            if slow {
                // The whole body is announced and then dribbled out: the harness polls its steering
                // once per delta, so this is what keeps a round in flight across a typed line.
                for line in payload.split_inclusive("\n\n") {
                    if write!(s, "{line}").is_err() || s.flush().is_err() {
                        // The cancel closed the connection. Nothing to answer.
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(TICK_MS));
                }
            } else {
                let _ = write!(s, "{payload}");
                let _ = s.flush();
            }
        }
    });
    Model {
        port,
        bodies,
        seen: n,
    }
}

/// A loopback model that answers NOTHING: every request is read and its stream is then held open,
/// silent, for the life of the process - the stalled server R421 is about. Requests are still
/// counted, so `count` says the round arrived.
fn silent_model() -> Model {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<Vec<String>>> = Default::default();
    let recorder = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let body = read_request(&mut s);
            // A request with no body is not a round: the usage poll's GET, answered and dropped
            // as `model` answers it, so the poll does not hang on a stub meant to stall rounds.
            if body.is_empty() {
                let _ = write!(
                    s,
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = s.flush();
                continue;
            }
            recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(body);
            // The stream is held open and silent: no byte ever comes back. Dropping `s` would
            // close it and turn the stall into a failure; it is leaked on purpose, and the
            // process ending the test ends it with the process.
            std::mem::forget(s);
        }
    });
    Model {
        port,
        bodies,
        seen: Arc::new(AtomicU64::new(0)),
    }
}

/// Drain one request - headers plus the body `Content-Length` names - and answer its body.
fn read_request(s: &mut TcpStream) -> String {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if let Some(head_end) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
            let have = acc.len() - (head_end + 4);
            let want = acc[..head_end]
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = String::from_utf8_lossy(line);
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if have >= want {
                return String::from_utf8_lossy(&acc[head_end + 4..head_end + 4 + want])
                    .into_owned();
            }
        }
        if acc.len() > (1 << 22) {
            break;
        }
    }
    String::new()
}

/// What one request said, folded to the facts this file asserts on.
struct Sent {
    model: String,
    /// The roles of the messages, in order.
    roles: Vec<String>,
    /// Which stub request each tick in the history came from: ` tick {at}-`, the round's index at
    /// the stub. A cancelled round's index is absent; a finished one's is there.
    tick_rounds: Vec<String>,
}

fn sent(body: &str) -> Sent {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let msgs = v["messages"].as_array().cloned().unwrap_or_default();
    let roles = msgs
        .iter()
        .map(|m| m["role"].as_str().unwrap_or("?").to_string())
        .collect();
    let whole = msgs
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let mut tick_rounds = Vec::new();
    let mut rest = whole.as_str();
    while let Some(at) = rest.find(" tick ") {
        let tail = &rest[at + 6..];
        let end = tail.find('-').unwrap_or(0);
        let round = tail[..end].to_string();
        if !tick_rounds.contains(&round) {
            tick_rounds.push(round);
        }
        rest = &tail[end..];
    }
    Sent {
        model: v["model"].as_str().unwrap_or_default().to_string(),
        roles,
        tick_rounds,
    }
}

// ---------------------------------------------------------------------------
// The driver
// ---------------------------------------------------------------------------

/// A question card as the head received it.
#[derive(Debug, Clone)]
struct Card {
    req_id: String,
    summary: String,
    choices: Vec<String>,
    because: String,
}

/// Everything one head has seen, folded to the facts this file asserts on.
#[derive(Default)]
struct Rec {
    pending: Vec<String>,
    applied: Vec<String>,
    /// Every `model_switch_not_applied` and `model_switch_not_asked` sentence - there must be none.
    refused: Vec<String>,
    cancelled: Vec<String>,
    slashes: Vec<String>,
    listing: String,
    failed: usize,
    failures: Vec<String>,
    /// The turn was interrupted by the daemon's own cancel, and nothing of it kept.
    interrupted: Vec<(String, bool)>,
    /// The stall reading (`ProviderTrouble` kind `stall`), which the plain line's cut rides on.
    stalled: usize,
    card: Option<Card>,
}

impl Rec {
    fn applied_one(&self) -> &str {
        self.applied.first().unwrap_or_else(|| {
            panic!(
                "no switch was applied: pending {:?}, refused {:?}",
                self.pending, self.refused
            )
        })
    }
}

enum Seen {
    Pending(String),
    Applied(String),
    Refused(String),
    Cancelled(String),
    TurnFailed(String),
    Interrupted(String, bool),
    Stalled,
    Slash(String),
    Card(Card),
    Rejected(String),
    Other,
}

fn classify(frame: ServerFrame) -> Seen {
    match frame {
        ServerFrame::Event(env) => match &env.event {
            SessionEvent::Warning { code, detail, .. } => match code.as_str() {
                "model_switch_pending" => Seen::Pending(detail.clone()),
                "model_switch_applied" => Seen::Applied(detail.clone()),
                "model_switch_not_applied" | "model_switch_not_asked" => {
                    Seen::Refused(detail.clone())
                }
                "model_switch_cancelled" => Seen::Cancelled(detail.clone()),
                "slash" | "slash_listing" => Seen::Slash(detail.clone()),
                _ => Seen::Other,
            },
            SessionEvent::ProviderTrouble { kind, .. } if kind == "stall" => Seen::Stalled,
            SessionEvent::TurnFailed { error, .. } => Seen::TurnFailed(error.clone()),
            SessionEvent::TurnInterrupted {
                reason,
                partial_kept,
                ..
            } => Seen::Interrupted(reason.clone(), *partial_kept),
            SessionEvent::DecisionRequested {
                req_id,
                kind,
                summary,
                choices,
                because,
                ..
            } if kind == "question" => Seen::Card(Card {
                req_id: req_id.clone(),
                summary: summary.clone(),
                choices: choices.clone(),
                because: because.clone(),
            }),
            _ => Seen::Other,
        },
        ServerFrame::Rejected { reason, .. } => Seen::Rejected(reason.clone()),
        _ => Seen::Other,
    }
}

/// Fold one frame in. A refused frame panics: every frame this driver sends is one the premise
/// depends on, and a rejection silently awaited would read as a timeout rather than as what it is.
fn fold(rec: &mut Rec, inb: Inbound) {
    match classify(Inbound::frame(inb)) {
        Seen::Pending(d) => rec.pending.push(d),
        Seen::Applied(d) => rec.applied.push(d),
        Seen::Refused(d) => rec.refused.push(d),
        Seen::Cancelled(d) => rec.cancelled.push(d),
        Seen::TurnFailed(e) => {
            rec.failed += 1;
            rec.failures.push(e);
        }
        Seen::Interrupted(r, k) => rec.interrupted.push((r, k)),
        Seen::Stalled => rec.stalled += 1,
        Seen::Slash(d) => rec.slashes.push(d),
        Seen::Card(c) => rec.card = Some(c),
        Seen::Rejected(reason) => {
            panic!("the daemon refused a frame this test depends on: {reason}")
        }
        Seen::Other => {}
    }
}

/// Pump until `done`, folding every frame in. The deadline is generous - it exists so a regression
/// reads as its missing fact rather than as a hung test.
fn watch(rx: &Receiver<Inbound>, rec: &mut Rec, done: impl Fn(&Rec) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && !done(rec) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(inb) => fold(rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
    }
}

/// Wait for a fact about the STUB, not about the socket - the request counts are the only thing
/// in this file that moves on the model's side of the wire.
fn until(what: &str, cond: impl Fn() -> bool) {
    assert!(
        support::wait::wait_until(support::wait::PATIENCE, cond),
        "waited {:?} for {what}",
        support::wait::PATIENCE
    );
}

/// Is the model's answer a row yet - the proof a turn finished, read off the daemon's snapshot.
fn answered(hub: &Hub) -> bool {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains(ANSWER)))
}

/// Every assistant row's text, in order: what the turn committed.
fn assistant_texts(hub: &Hub) -> Vec<String> {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .filter_map(|i| match i {
            TranscriptItem::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A config for one session of this file, on the box's own vocabulary.
fn config(scratch: &std::path::Path, gguf: &std::path::Path, tag: &str, provider: &str) -> Config {
    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("the workspace");
    if !ws.join(TOOL_FILE).exists() {
        std::fs::write(ws.join(TOOL_FILE), "the file a tool round reads\n").expect("the file");
    }
    let mut cfg = Config::for_this_box(&ws);
    // Not this box's configuration (`wired.rs`'s rule): no web search, no permission file.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    cfg.vocab_gguf = Some(gguf.to_path_buf());
    cfg.session_id = format!("model-when-{tag}");
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.provider = Some(ProviderConfig {
        name: provider.to_string(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    cfg.http_retries = 0;
    // And none of the daemon's outage rungs (R516's rule): a retryable refusal is re-taken after
    // each of `Config::for_this_box`'s MINUTES-long `endpoint_waits`, so a scenario standing in a
    // door that refuses would be waited out instead of showing the round it means to show.
    cfg.endpoint_waits = Vec::new();
    cfg.limit_retry_rounds = 0;
    cfg
}

/// One session, one daemon, one head, with the driver on a thread of its own. When `body`
/// returns this asks `/models`, which is the turn's own end, and then closes the registry
/// which is what ends `daemon.run`.
fn drive<F>(parts: &Parts, cfg: Config, body: F) -> (Rec, Arc<Hub>)
where
    F: FnOnce(&mut HeadClient, &Receiver<Inbound>, &Arc<Hub>, &mut Rec) + Send + 'static,
{
    let session = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(session.clone(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let daemon = Daemon::serve(registry.clone(), &cfg.socket).expect("the socket binds");
    let (client, _hello, reader) = HeadClient::attach(
        &cfg.socket,
        &session,
        0,
        "tui",
        "model-when-test",
        Caps::default(),
    )
    .expect("a head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let hub = registry
        .get(&session)
        .expect("the session is in the registry");
    let mut sessions =
        Sessions::open_first(parts, cfg.clone(), registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            let mut client = client;
            let mut rec = Rec::default();
            // The registry is closed even if the driver panics: a panic here would otherwise leave
            // `daemon.run` blocked on a bell nobody rings, and a regression would read as a hung
            // test rather than as the missing fact it is.
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                body(&mut client, &rx, &hub, &mut rec);
                let before = rec.slashes.len();
                client
                    .slash(0, "models")
                    .expect("the listing frame goes out");
                let deadline = Instant::now() + Duration::from_secs(30);
                while Instant::now() < deadline && rec.slashes.len() == before {
                    match rx.recv_timeout(Duration::from_millis(250)) {
                        Ok(inb) => fold(&mut rec, inb),
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(e) => panic!("the head's pump died: {e}"),
                    }
                }
                rec.listing = rec.slashes.get(before).cloned().unwrap_or_default();
            }));
            registry.close();
            if let Err(why) = ran {
                std::panic::resume_unwind(why);
            }
            rec
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("the driver thread");
    daemon.shutdown();
    (rec, hub)
}

/// Let a streaming round get a few ticks out, so the cancel has a half answer to drop.
fn let_it_tick() {
    std::thread::sleep(Duration::from_millis(TICK_MS * 3));
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// The whole of the rule, measured once, in one process.
#[test]
fn a_switch_asked_for_mid_turn_takes_effect_at_the_moment_chosen() {
    // A head cannot attach from inside a session's tool group, and this test is one when a tool
    // call runs it: its own session first, which is the guard's own escape (`peer.rs`).
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot.
    unsafe {
        libc::setsid();
    }
    let Some(gguf) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    // The operator's `providers.toml` must not be touched: point the config home at a scratch
    // directory for this process.
    let scratch = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-model-when-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this test binary has one test, and everything below runs in sequence on this thread or
    // on threads it starts afterwards; nothing reads the environment concurrently with these calls.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("GLM_API_KEY");
    }

    let here = model(&[Act::TicksThenTool]);
    let next = model(&[Act::Answer]);
    let later = model(&[Act::ToolCall, Act::TicksThenTool, Act::TicksThenTool]);
    // I (R421) starts on a door that says NOTHING, so its own name keeps the other scenarios'
    // `deepseek` door answering where they expect it. The name must be one the box's registry
    // knows - `grok` is, and no other scenario spends it.
    let silent = silent_model();
    // J's door: a turn with an END of its own (a streaming round, another streaming round, an
    // answer), so the card it is posed over has a turn to be answered in. `glm-coding-cn` is the
    // one chat-completions preset of the box's registry none of the other scenarios spends.
    let ending = model(&[Act::TicksThenTool, Act::TicksThenTool, Act::Answer]);
    let providers = format!(
        "# Written by model_switch_when.rs. Nothing here is the operator's file.\n\
         [deepseek]\nkey = \"sk-test\"\n\
         url = \"http://127.0.0.1:{}/v1/chat/completions\"\n\n\
         [glm]\nkey = \"sk-test\"\n\
         url = \"http://127.0.0.1:{}/v1/chat/completions\"\n\n\
         [glm-coding]\nkey = \"sk-test\"\n\
         url = \"http://127.0.0.1:{}/v1/chat/completions\"\n\n\
         [grok]\nkey = \"sk-test\"\n\
         url = \"http://127.0.0.1:{}/v1/chat/completions\"\n\n\
         [glm-coding-cn]\nkey = \"sk-test\"\n\
         url = \"http://127.0.0.1:{}/v1/chat/completions\"\n",
        here.port, next.port, later.port, silent.port, ending.port
    );
    std::fs::write(scratch.join("letibot/providers.toml"), providers).expect("the config file");

    let first = config(&scratch, &gguf, "probe", HERE);
    let parts = Parts::load(&first).expect("the vocabulary loads");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    // E. `at the next round`, typed while the call is streaming: the call and its tool call
    // finish, and the next round is the new model's first request.
    here.forget();
    next.forget();
    let (h, _n) = (here.clone(), next.clone());
    let (rec, _hub) = drive(
        &parts,
        config(&scratch, &gguf, "next-round", HERE),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            until("the streaming round to arrive", || h.count() >= 1);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} next-round"))
                .expect("the shortcut's line is accepted");
            // Said at once, in the pending line's words, and then the switch lands at the boundary.
            watch(rx, rec, |rec| {
                rec.pending.iter().any(|p| p.contains("at the next round"))
            });
            until("the new model's answer", || answered(hub));
            watch(rx, rec, |rec| !rec.applied.is_empty());
        },
    );
    assert_eq!(
        here.count(),
        1,
        "the streaming round went to the model the turn started on, and no other did: {:?} · pending {:?} · applied {:?}",
        here.sent()
            .iter()
            .map(|b| sent(b).model)
            .collect::<Vec<_>>(),
        rec.pending,
        rec.applied
    );
    assert_eq!(
        next.count(),
        1,
        "the next round was the new model's first request: {:?}",
        next.sent()
    );
    let went = sent(&next.sent()[0]);
    assert_eq!(went.model, "glm-4.6");
    assert_eq!(
        went.roles.last().map(String::as_str),
        Some("tool"),
        "the round after the tool call is what the new model was asked to continue: {:?}",
        went.roles
    );
    assert!(
        went.tick_rounds.iter().any(|r| r == "0"),
        "the finished round's text is in the history the new model continues: {:?}",
        went.tick_rounds
    );
    assert!(
        rec.applied_one().contains(
            "the call in flight and its tool calls are done, so the switch to glm/glm-4.6 stands"
        ),
        "the switch is said to stand at the boundary, once: {:?}",
        rec.applied
    );
    assert_eq!(rec.applied.len(), 1, "said once: {:?}", rec.applied);
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);
    assert_eq!(rec.failed, 0, "the turn went on: {:?}", rec.failures);
    assert!(
        rec.listing.contains("now answering: glm/glm-4.6 (metered)"),
        "and the session says where it is: {}",
        rec.listing
    );

    // F. `now`, typed while the call is streaming: cancelled at its next token, the half answer
    // dropped, and exactly one re-ask on the new model - which is this round's, not a new turn's.
    here.forget();
    next.forget();
    let (h, n) = (here.clone(), next.clone());
    let (rec, hub) = drive(
        &parts,
        config(&scratch, &gguf, "now", HERE),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            until("the streaming round to arrive", || h.count() >= 1);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} now"))
                .expect("the shortcut's line is accepted");
            until("the new model's answer", || answered(hub));
            watch(rx, rec, |rec| !rec.applied.is_empty());
        },
    );
    assert_eq!(
        here.count(),
        1,
        "the cancelled round was not asked again on the model it started on"
    );
    assert_eq!(
        n.count(),
        1,
        "exactly one re-ask went out on the new model: {:?}",
        n.sent()
    );
    let again = sent(&n.sent()[0]);
    assert_eq!(again.model, "glm-4.6");
    assert!(
        again.roles.last().map(String::as_str) == Some("user"),
        "nothing of the cancelled round was committed, so the re-ask ends where the prompt did: {:?}",
        again.roles
    );
    assert!(
        again.tick_rounds.is_empty(),
        "the half answer was dropped, not re-sent: {:?}",
        again.tick_rounds
    );
    assert!(
        rec.interrupted
            .iter()
            .any(|(r, kept)| r == "steering_urgent" && !kept),
        "the head was told the round was interrupted with nothing kept: {:?}",
        rec.interrupted
    );
    assert!(
        assistant_texts(&hub).iter().all(|t| !t.contains(" tick ")),
        "a tick of the half answer became a row: {:?}",
        assistant_texts(&hub)
    );
    assert!(
        assistant_texts(&hub).iter().any(|t| t.contains(ANSWER)),
        "the re-ask's answer is the turn's: {:?}",
        assistant_texts(&hub)
    );
    assert_eq!(
        rec.failed, 0,
        "the turn went on after the cancel: {:?}",
        rec.failures
    );
    assert!(
        rec.applied_one()
            .contains("cancelled for the switch to glm/glm-4.6")
            && rec.applied_one().contains("half answer is dropped"),
        "the cancel is said once, with what it cost: {:?}",
        rec.applied
    );
    assert_eq!(rec.applied.len(), 1, "{:?}", rec.applied);
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);

    // G. The card: `/models NAME when` typed while the call streams is taken at the next round
    // BOUNDARY - R500's door, the one that can record the moment before it poses the card - so the
    // card is posed there, while the round after it already goes out on the model the turn started
    // on. The head's answer is the moment, and the call in flight WHEN IT IS ANSWERED is the one that
    // finishes there (`SwitchWhen::NextRound`: the call in flight and its tool calls finish, and the
    // next call goes to the new model). So `here` is asked for the round the line was typed in AND
    // for the round the answer arrived in, and the round after that one is the new model's. Posing
    // the question earlier is the one thing that would save the second round, and it would undo
    // R500's door: a card can stand for its whole 300-second patience, and no boundary may hold a
    // turn on a person.
    here.forget();
    next.forget();
    let (h, n) = (here.clone(), next.clone());
    let (rec, _hub) = drive(
        &parts,
        config(&scratch, &gguf, "card", HERE),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            until("the streaming round to arrive", || h.count() >= 1);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} when"))
                .expect("the ask is accepted");
            watch(rx, rec, |rec| rec.card.is_some());
            let card = rec.card.clone().expect("the card was posed");
            // The head answers "at the next round".
            client
                .answer_question(&card.req_id, QuestionAnswer::choosing(1))
                .expect("the answer goes out");
            until("the new model's answer", || answered(hub));
            watch(rx, rec, |rec| !rec.applied.is_empty());
        },
    );
    let card = rec.card.clone().expect("the card was posed");
    assert!(
        card.summary.contains("switch to glm/glm-4.6"),
        "{}",
        card.summary
    );
    assert_eq!(
        card.choices.len(),
        5,
        "four moments and the cancel: {:?}",
        card.choices
    );
    assert!(
        card.choices[0].starts_with("after the current turn"),
        "{:?}",
        card.choices
    );
    assert!(
        card.choices[1].starts_with("at the next round"),
        "{:?}",
        card.choices
    );
    assert!(
        card.choices[2].starts_with("now, abort the current call"),
        "{:?}",
        card.choices
    );
    assert!(
        card.choices[3].starts_with("on compaction -"),
        "the fourth moment, and it says who writes the summary: {:?}",
        card.choices
    );
    assert!(
        card.choices[3].contains("glm/glm-4.6's first request is the round on the compacted base"),
        "{}",
        card.choices[3]
    );
    assert!(
        card.choices[4].starts_with("cancel -"),
        "and the way out: {:?}",
        card.choices
    );
    assert!(
        card.choices[2].contains("only the half answer is lost"),
        "the cloud path's cost, on its own choice: {:?}",
        card.choices
    );
    // Each cost is said once: the cache's on the card, with the real count.
    assert_eq!(
        card.because.matches("cache is not reused").count(),
        1,
        "{}",
        card.because
    );
    assert!(
        card.because
            .contains("tokens are sent again on glm/glm-4.6"),
        "{}",
        card.because
    );
    assert!(
        card.choices.iter().all(|c| !c.contains("cache")),
        "and not once more per choice: {:?}",
        card.choices
    );
    assert_eq!(
        here.count(),
        2,
        "the old door is asked for the round the line was typed in and for the round the card was \
         answered in, and no more: pending {:?} · applied {:?} · refused {:?} · failed {:?}",
        rec.pending,
        rec.applied,
        rec.refused,
        rec.failures
    );
    assert_eq!(
        n.count(),
        1,
        "and the next round was the new model's: {:?}",
        n.sent()
    );
    assert_eq!(
        sent(&n.sent()[0]).roles.last().map(String::as_str),
        Some("tool")
    );
    // R500's pre-pend: the line is recorded for the turn's end before the card is posed, so an
    // unanswered card still lands at the turn's end; the answer promotes that record, once.
    assert_eq!(
        rec.pending.len(),
        1,
        "the wait the card was posed over, said once: {:?}",
        rec.pending
    );
    assert!(
        rec.pending[0].contains("when this turn ends"),
        "and it is the turn-end default the answer promotes: {:?}",
        rec.pending
    );
    assert!(
        rec.applied_one()
            .contains("promoted from turn-end to next-round")
            && rec
                .applied_one()
                .contains("the call in flight and its tool calls are done"),
        "the chosen moment is the one that took, over the default the line recorded: {:?}",
        rec.applied
    );
    assert_eq!(rec.applied.len(), 1, "said once: {:?}", rec.applied);
    assert_eq!(rec.failed, 0, "{:?}", rec.failures);
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);

    // H1. The shortcuts, promoting a pending default: `/models NAME` typed in flight waits for
    // the turn as it always has; `next-round` behind it moves the switch to the boundary, said
    // once as a promotion.
    later.forget();
    next.forget();
    let (l, n) = (later.clone(), next.clone());
    let (rec, _hub) = drive(
        &parts,
        config(&scratch, &gguf, "promote-round", LATER),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            // Round 0 is the instant tool call; round 1 streams.
            watch(rx, rec, |_| l.count() >= 2);
            assert!(
                l.count() >= 2,
                "round 1 never started: the model saw {:?}, the turn {:?}",
                l.sent().iter().map(|b| sent(b).model).collect::<Vec<_>>(),
                rec.failures
            );
            client
                .slash(0, &format!("models {THERE}"))
                .expect("the plain switch is accepted");
            // Taken at the next attempt, as it always was: round 2 opens with it recorded.
            watch(rx, rec, |rec| {
                rec.pending
                    .iter()
                    .any(|p| p.contains("when this turn ends"))
            });
            until("round 2 to stream", || l.count() >= 3);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} next-round"))
                .expect("the shortcut's line is accepted");
            watch(rx, rec, |rec| {
                rec.pending.iter().any(|p| p.contains("at the next round"))
            });
            until("the new model's answer", || answered(hub));
            watch(rx, rec, |rec| !rec.applied.is_empty());
        },
    );
    assert_eq!(
        later.count(),
        3,
        "three rounds on the model the turn started on"
    );
    assert_eq!(
        n.count(),
        1,
        "the fourth round was the new model's: {:?}",
        n.sent()
    );
    let fourth = sent(&n.sent()[0]);
    assert!(
        fourth.roles.windows(2).any(|w| w == ["assistant", "tool"]),
        "it continues this turn's tool rounds, whoever spoke last: {:?}",
        fourth.roles
    );
    assert_eq!(
        rec.pending.len(),
        2,
        "the wait, then the promotion: {:?}",
        rec.pending
    );
    assert!(
        rec.applied_one()
            .contains("the switch to glm/glm-4.6 is promoted from turn-end to next-round"),
        "the promotion is said once, in the row that makes it: {:?}",
        rec.applied
    );
    assert_eq!(rec.applied.len(), 1, "{:?}", rec.applied);
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);
    assert_eq!(rec.failed, 0, "{:?}", rec.failures);

    // H2. `abort now` behind the same wait: the streaming round is cancelled and asked again on
    // the new model, once.
    later.forget();
    next.forget();
    let (l, n) = (later.clone(), next.clone());
    let (rec, hub) = drive(
        &parts,
        config(&scratch, &gguf, "promote-now", LATER),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            until("the streaming round to arrive", || l.count() >= 2);
            client
                .slash(0, &format!("models {THERE}"))
                .expect("the plain switch is accepted");
            watch(rx, rec, |rec| {
                rec.pending
                    .iter()
                    .any(|p| p.contains("when this turn ends"))
            });
            until("round 2 to stream", || l.count() >= 3);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} now"))
                .expect("the shortcut's line is accepted");
            until("the new model's answer", || answered(hub));
            watch(rx, rec, |rec| !rec.applied.is_empty());
        },
    );
    assert_eq!(
        later.count(),
        3,
        "round 2 was cancelled, not finished and repeated"
    );
    assert_eq!(
        n.count(),
        1,
        "exactly one re-ask on the new model: {:?}",
        n.sent()
    );
    let again = sent(&n.sent()[0]);
    assert!(
        again.roles.windows(2).any(|w| w == ["assistant", "tool"]),
        "the re-ask continues this turn's tool rounds, whoever spoke last: {:?}",
        again.roles
    );
    assert!(
        again.tick_rounds.iter().all(|r| r != "2") && again.tick_rounds.iter().any(|r| r == "1"),
        "round 1's text stays in the history and the cancelled round 2's does not: {:?}",
        again.tick_rounds
    );
    assert!(
        rec.applied_one().contains("promoted from turn-end to now")
            && rec.applied_one().contains("cancelled for the switch"),
        "the promotion and the cancel, in one row: {:?}",
        rec.applied
    );
    assert_eq!(rec.applied.len(), 1, "{:?}", rec.applied);
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);
    assert_eq!(rec.failed, 0, "{:?}", rec.failures);
    assert!(
        assistant_texts(&hub)
            .iter()
            .all(|t| !t.contains(" tick 2-")),
        "the cancelled round's half answer stayed dropped, and round 1's own text stayed: {:?}",
        assistant_texts(&hub)
    );

    // I (R421). A PLAIN `/models NAME` typed while the round is STALLED on a server that says
    // nothing: the line is taken up where the round listens - the steering poll, on the silence
    // watch's reading - and cuts the round as `now` would: answered to the asker within seconds,
    // re-asked once on the new model, and the turn completes there. The progress case is H1's:
    // with the flag down, the plain line keeps its wait for the attempt boundary.
    silent.forget();
    next.forget();
    let (s, n) = (silent.clone(), next.clone());
    let s_in = s.clone();
    let mut stalled_cfg = config(&scratch, &gguf, "stalled-switch", "grok");
    // The stall reading the cut rides on fires at `slow_notice_seconds`; a second rather than the
    // built-in 15, so the scenario waits a second and not a quarter of a minute.
    let deadline_file = scratch.join("letibot/leticode-stalled.toml");
    std::fs::write(&deadline_file, "[provider.grok]\nslow_notice_seconds = 1\n")
        .expect("the deadline file");
    stalled_cfg.leticode = letibot_harnessd::leticode_config::LeticodeConfig::load(&deadline_file)
        .expect("the deadline file parses");
    let (rec, hub) = drive(&parts, stalled_cfg, move |client, rx, hub, rec| {
        client.prompt(0, PROMPT).expect("the prompt is accepted");
        until("the stalled round to arrive", || s_in.count() >= 1);
        // The stall reading first, before any line is typed: it is the flag's own news, and
        // the watch sets the flag before it says the word.
        watch(rx, rec, |rec| rec.stalled >= 1);
        client
            .slash(0, &format!("models {THERE}"))
            .expect("the plain switch is accepted");
        // Answered to the asker - the `slash` code `leticode_model` waits on - and the wait
        // is the point: the bug was a switch that never came back for two minutes.
        let asked = Instant::now();
        watch(rx, rec, |rec| !rec.slashes.is_empty());
        let answer_wait = asked.elapsed();
        assert!(
            !rec.slashes.is_empty() && answer_wait < Duration::from_secs(20),
            "the stalled round took {answer_wait:?} to answer the plain line"
        );
        until("the new model's answer", || answered(hub));
        watch(rx, rec, |rec| !rec.applied.is_empty());
    });
    assert!(
        rec.stalled >= 1,
        "the stall reading never arrived: {:?}",
        rec.failures
    );
    assert_eq!(
        s.count(),
        1,
        "the stalled round arrived once and was never answered: {:?}",
        s.sent()
    );
    assert_eq!(
        n.count(),
        1,
        "exactly one re-ask went out on the new model: {:?}",
        n.sent()
    );
    let again = sent(&n.sent()[0]);
    assert_eq!(again.model, "glm-4.6");
    assert!(
        again.roles.last().map(String::as_str) == Some("user"),
        "nothing of the stalled round was committed, so the re-ask ends where the prompt did: {:?}",
        again.roles
    );
    assert_eq!(rec.failed, 0, "the turn went on: {:?}", rec.failures);
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);
    assert!(
        rec.pending.is_empty(),
        "the plain line is answered as the switch it is, not parked as pending: {:?}",
        rec.pending
    );
    let answer = rec.slashes.first().expect("the plain line was answered");
    assert!(
        answer.starts_with(&format!("/models {THERE}\n")),
        "the answer leads with the line that asked it: {answer}"
    );
    assert!(
        answer.contains("cancelled and asked again"),
        "and says in the pending line's own words what the cut will do: {answer}"
    );
    assert!(
        rec.applied_one()
            .contains("cancelled for the switch to glm/glm-4.6"),
        "the cancel is said once, with what it cost: {:?}",
        rec.applied
    );
    assert_eq!(rec.applied.len(), 1, "{:?}", rec.applied);
    assert!(
        assistant_texts(&hub).iter().any(|t| t.contains(ANSWER)),
        "the turn completed on the new model: {:?}",
        assistant_texts(&hub)
    );

    // J. The card's CANCEL. The switch the line pre-pended is called off - said once, in the
    // pending line's own words - and the turn finishes on the door it started on. The new door is
    // never asked at all, and nothing is applied.
    ending.forget();
    next.forget();
    let (e, _n) = (ending.clone(), next.clone());
    let (rec, _hub) = drive(
        &parts,
        config(&scratch, &gguf, "card-cancel", "glm-coding-cn"),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            until("the streaming round to arrive", || e.count() >= 1);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} when"))
                .expect("the ask is accepted");
            watch(rx, rec, |rec| rec.card.is_some());
            let card = rec.card.clone().expect("the card was posed");
            client
                .answer_question(&card.req_id, QuestionAnswer::choosing(4))
                .expect("the cancel goes out");
            watch(rx, rec, |rec| {
                rec.pending.iter().any(|p| p.contains("called off"))
            });
            until("the turn to finish where it started", || answered(hub));
        },
    );
    assert_eq!(
        rec.pending.len(),
        2,
        "the wait the card was posed over, then the calling-off: {:?}",
        rec.pending
    );
    assert!(
        rec.pending[0].contains("when this turn ends"),
        "R500's pre-pend, which is what the cancel has to undo: {:?}",
        rec.pending
    );
    assert!(
        rec.pending[1].contains("the switch to glm/glm-4.6 is called off")
            && rec.pending[1].contains("turns stay on glm-coding-cn/deepseek-chat"),
        "the cancel is said in the pending line's words, naming where turns stay: {:?}",
        rec.pending
    );
    assert!(
        rec.applied.is_empty(),
        "nothing was made: {:?}",
        rec.applied
    );
    assert_eq!(
        next.count(),
        0,
        "the new door was never asked: {:?}",
        next.sent()
    );
    assert_eq!(
        ending.count(),
        3,
        "the turn ran to its end on the door it started on: {:?}",
        ending.sent()
    );
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);
    assert_eq!(rec.failed, 0, "the turn went on: {:?}", rec.failures);

    // K. `on-compaction`, typed BETWEEN turns: the switch is recorded and said, and no turn takes
    // it. The turn after it runs on the model the session is on, because the moment it waits for is
    // a fold and none has come. (A turn-end switch typed here would have been applied by that turn.)
    ending.forget();
    next.forget();
    let (e, _n) = (ending.clone(), next.clone());
    let (rec, _hub) = drive(
        &parts,
        config(&scratch, &gguf, "fold-moment", "glm-coding-cn"),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            // BETWEEN turns means the first turn has answered and ended - not that its last
            // request reached the stub, which can still be mid-flight and would make the slash
            // land in the turn or the next prompt a steer instead of a turn of its own.
            until("the first turn to answer and end", || {
                answered(hub) && !hub.turn_in_flight()
            });
            client
                .slash(0, &format!("models {THERE} on-compaction"))
                .expect("the fold-bound line is accepted");
            watch(rx, rec, |rec| {
                rec.pending
                    .iter()
                    .any(|p| p.contains("when this session next compacts"))
            });
            // A turn after it, which is where a switch that waited for the turn would have taken
            // effect.
            client
                .prompt(1, PROMPT)
                .expect("the second prompt is accepted");
            until("the second turn to answer", || e.count() >= 4);
        },
    );
    assert_eq!(
        rec.pending.len(),
        1,
        "the fold-bound wait, said once: {:?}",
        rec.pending
    );
    assert!(
        rec.pending[0].contains("glm/glm-4.6")
            && rec.pending[0].contains("when this session next compacts"),
        "{}",
        rec.pending[0]
    );
    assert!(
        rec.applied.is_empty(),
        "a turn is not a fold: {:?}",
        rec.applied
    );
    assert_eq!(
        next.count(),
        0,
        "the new door was never asked, so no turn went there: {:?}",
        next.sent()
    );
    assert_eq!(
        ending.count(),
        4,
        "both turns ran on the model the session is on: {:?}",
        ending.sent()
    );
    assert!(rec.refused.is_empty(), "{:?}", rec.refused);
    assert_eq!(rec.failed, 0, "{:?}", rec.failures);

    // L. The CHILDREN's card cancelled while this session's OWN switch waits. One `the_ask` answers
    // both scopes' cards, so the leak this pins is a cancel on the children's card reaching for the
    // conversation's pending switch. A fold-bound switch is pended by the same turn (nothing but a
    // fold takes it), the children's cancel is answered over it, and the switch is still waiting.
    ending.forget();
    next.forget();
    let (e, n) = (ending.clone(), next.clone());
    let (rec, _hub) = drive(
        &parts,
        config(&scratch, &gguf, "children-cancel", "glm-coding-cn"),
        move |client, rx, hub, rec| {
            client.prompt(0, PROMPT).expect("the prompt is accepted");
            until("the streaming round to arrive", || e.count() >= 1);
            let_it_tick();
            client
                .slash(0, &format!("models {THERE} on-compaction"))
                .expect("the fold-bound line is accepted");
            client
                .slash(0, &format!("models {THERE} --subagents when"))
                .expect("the children's ask is accepted");
            watch(rx, rec, |rec| rec.card.is_some());
            let card = rec.card.clone().expect("the children's card was posed");
            assert!(
                card.summary.contains("subagents"),
                "the card posed was the children's: {:?}",
                card.summary
            );
            client
                .answer_question(&card.req_id, QuestionAnswer::choosing(4))
                .expect("the cancel goes out");
            watch(rx, rec, |rec| {
                rec.refused
                    .iter()
                    .any(|r| r.contains("subagents was cancelled"))
            });
            until("the turn to finish", || answered(hub));
        },
    );
    assert!(
        rec.pending
            .iter()
            .any(|p| p.contains("when this session next compacts")),
        "this session's own fold-bound switch is still waiting: {:?}",
        rec.pending
    );
    assert!(
        !rec.pending.iter().any(|p| p.contains("called off")),
        "the children's cancel did not call off the conversation's switch: {:?}",
        rec.pending
    );
    assert!(
        rec.applied.is_empty(),
        "a children's cancel moves nothing: {:?}",
        rec.applied
    );
    assert_eq!(n.count(), 0, "the new door was never asked: {:?}", n.sent());
    assert_eq!(rec.failed, 0, "the turn went on: {:?}", rec.failures);

    let _ = std::fs::remove_dir_all(&scratch);
}
