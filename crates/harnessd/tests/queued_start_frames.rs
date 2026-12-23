//! R722: the three frames a `leticode_start` queues for a session its worker has not
//! opened yet - the model, the point, the brief - land in that order BEFORE the first
//! request, and a first round that comes back refused sends the SAME prompt to the
//! fallback.
//!
//! The report (lab1x3, 2026-12-22): a seat started a session with `leticode_start`, the answer
//! said `queued: ["model", "mode", "brief"]`, the provider was out of quota, and the turn that
//! then ran was the daemon's default model, at the default point, with no brief in it.
//!
//! * **A** - the three frames arrive on a session that is not open. A prompt opens one; a queued
//!   model line and a queued point frame must open it the same way, or the FIFO order the answer
//!   promised is a lie and the frame that was refused is simply gone.
//! * **B** - the first round of the brief's turn is refused by a rate limit and the session moves
//!   to the fallback. The continuation must carry the brief: a fallback is the same work on
//!   another door, not a new session.
//!
//! One `#[test]`, two scenarios in sequence, for the reason every file of this shape has it:
//! `XDG_CONFIG_HOME` is process-global and libtest runs the `#[test]`s in one binary in parallel,
//! so two tests would fight over the config home. See `provider_trouble.rs`, `billing_refusal.rs`.
//!
//! Nothing here needs a real GGUF: `cfg.vocab_gguf = None` is the byte vocabulary, so the
//! conversation is built the same way on a box with no model shards as on one with them.

use std::collections::VecDeque;
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::{Dialect, Outcome, Parts, Sessions};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use letibot_sessionlog::server::serve_registry;

mod support;
use support::stub::{answer_probe, is_probe, read_request};

/// The brief the seat asked for, unmistakable inside a request body.
const BRIEF: &str = "r722 the brief a seat queued at start";
const ANSWER: &str = "r722 answered";
/// The body the incident's provider answered with: a weekly cap, no `Retry-After`, no instant.
const REFUSAL: &str = "{\"error\":{\"message\":\"Weekly/Monthly Limit Exhausted.\"}}";

macro_rules! until {
    ($what:expr, $cond:expr) => {
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline && !({ $cond }) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!({ $cond }, "timed out waiting for {}", $what);
    };
}

// ---------------------------------------------------------------------------
// The provider doors.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Act {
    Answer,
    /// The weekly cap, as the endpoint actually says it.
    Refuse,
}

/// One loopback door, counting what the SESSION asked it for.
struct Model {
    port: u16,
    /// Request bodies in order. A probe is answered and NOT recorded: the question here is what
    /// the session's rounds asked for, not what the daemon's usage poll asked.
    bodies: Arc<Mutex<VecDeque<String>>>,
}

impl Model {
    fn sent(&self) -> Vec<String> {
        self.bodies.lock().unwrap().iter().cloned().collect()
    }
}

fn model(acts: &[Act]) -> Model {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the stub");
    let port = listener.local_addr().unwrap().port();
    let bodies: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let script: Vec<Act> = acts.to_vec();
    let bs = bodies.clone();
    std::thread::spawn(move || {
        for act in script {
            let Ok((mut s, _)) = listener.accept() else {
                return;
            };
            let (line, body) = read_request(s.try_clone().expect("a second handle"));
            // A capability probe is answered whatever this door is otherwise doing: refusing one
            // would make the harness give up on the door, which is not what is measured here.
            if is_probe(&line, &body) {
                let _ = answer_probe(s);
                continue;
            }
            bs.lock().unwrap().push_back(body);
            match act {
                Act::Answer => {
                    let body = format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
                         data: [DONE]\n\n"
                    );
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.flush();
                }
                Act::Refuse => {
                    let _ = write!(
                        s,
                        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{REFUSAL}",
                        REFUSAL.len()
                    );
                    let _ = s.flush();
                }
            }
        }
    });
    Model { port, bodies }
}

/// What one request asks for: the model named on the wire, and whether the brief is in it.
#[derive(Debug, Clone, PartialEq)]
struct Request {
    model: String,
    has_brief: bool,
}

fn request(body: &str) -> Request {
    let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    Request {
        model: v["model"].as_str().unwrap_or_default().to_string(),
        has_brief: body.contains(BRIEF),
    }
}

// ---------------------------------------------------------------------------
// A session, and the start a seat queues for it.
// ---------------------------------------------------------------------------

/// Give a session its own socket, store and provider file, and put it on `door`.
fn session_cfg(scratch: &Path, tag: &str, door: &str, model_name: &str) -> Config {
    let ws = scratch.join("ws");
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    // Not this box's configuration (`wired.rs`'s rule): no web search, no permission file, the
    // byte vocabulary so this runs on a box with no model shards, and this file's own four doors
    // rather than the operator's - the URL a round is POSTed to is one of the stubs.
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    cfg.vocab_gguf = None;
    cfg.session_id = format!("r722-{tag}");
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.providers_file = Some(scratch.join("providers.toml"));
    cfg.provider = Some(ProviderConfig {
        name: door.to_string(),
        model: Some(model_name.to_string()),
        api_key: None,
        thinking: false,
    });
    // Neither the provider's `Retry-After` nor the outage rungs may be what holds the turn: the
    // question is which door and whose brief, not how long the ladder is (`store_writes.rs:47`).
    cfg.http_retries = 0;
    cfg.limit_retry_rounds = 0;
    cfg.endpoint_waits = Vec::new();
    cfg
}

/// Take every command the registry queued for `session`, in order, and dispatch it the way the
/// worker does. A `Failed` in what comes back is a frame that was refused.
fn drain(sessions: &mut Sessions, hub: &Arc<Hub>, session: &str) -> Vec<String> {
    let mut refused = Vec::new();
    while let Some(cmd) = hub.try_command() {
        if let Outcome::Failed(why) = sessions.dispatch(session, &cmd) {
            refused.push(format!("{:?}: {why}", cmd.kind));
        }
    }
    refused
}

/// What the head was told, in the order it was told.
#[derive(Default)]
struct Said {
    /// `code: detail`, in the order the daemon raised them.
    warnings: Vec<String>,
    /// The reasons the daemon rejected a frame outright.
    rejected: Vec<String>,
    /// How many warnings had been raised when the turn started. "Before any tool call" is a
    /// position in this list, and nothing else on a session this short.
    warnings_when_turn_started: Option<usize>,
    turn_ended: bool,
}

/// Read the head's stream until it goes quiet: the dispatch that produced these frames has
/// already returned, so everything it published is on the wire.
fn said(rx: &Receiver<Inbound>) -> Said {
    let mut out = Said::default();
    let deadline = Instant::now() + Duration::from_secs(25);
    while Instant::now() < deadline {
        let inb = match rx.recv_timeout(Duration::from_millis(700)) {
            Ok(inb) => inb,
            Err(_) => break,
        };
        match Inbound::frame(inb) {
            ServerFrame::Event(env) => match &env.event {
                SessionEvent::Warning { code, detail, .. } => {
                    out.warnings.push(format!("{code}: {detail}"));
                }
                SessionEvent::TurnStarted { .. } => {
                    out.warnings_when_turn_started = Some(out.warnings.len());
                }
                SessionEvent::TurnFinished { .. } | SessionEvent::TurnFailed { .. } => {
                    out.turn_ended = true
                }
                _ => {}
            },
            ServerFrame::Rejected { reason, .. } => out.rejected.push(reason.clone()),
            _ => {}
        }
    }
    out
}

/// The session a seat started: in the registry, with its queue, and with NOTHING having opened
/// its harness. That is the state between `Registry::create` and the worker's `Work::Open`, and
/// the state a failed `Work::Open` leaves behind (`daemon.rs:538` only warns `open_failed`).
fn head_on(socket: &Path, session: &str, tag: &str) -> (HeadClient, Receiver<Inbound>) {
    let (client, _hello, reader) =
        HeadClient::attach(socket, session, 0, "remote", tag, Caps::default())
            .expect("a head attaches to the session the registry just created");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    (client, rx)
}

// ---------------------------------------------------------------------------
// The one test.
// ---------------------------------------------------------------------------

#[test]
fn a_start_queued_before_the_session_is_open_lands_in_order() {
    let scratch = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-r722-queued-start-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
    ));
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this binary has one test, and everything below runs in sequence on this thread or on
    // threads it starts afterwards; nothing reads the environment concurrently with these calls.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("GLM_API_KEY");
    }
    letibot_harnessd::harness::forget_daemon_wide_limits();

    // Four doors: the daemon's default and the model a seat queues, then a refusing one and the
    // fallback it must move to. Each preset carries a model of its OWN, so a request that names a
    // different one is proof the queued line landed, not merely that the door exists.
    let alpha = model(&[Act::Answer; 4]);
    let beta = model(&[Act::Answer; 4]);
    let gamma = model(&[Act::Refuse; 4]);
    let delta = model(&[Act::Answer; 4]);
    let one = |name: &str, port: u16| {
        format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\nmodel = \"{name}-preset\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\nkey = \"sk-test\"\nwindow = 32768\n"
        )
    };
    std::fs::write(
        scratch.join("providers.toml"),
        format!(
            "# Written by queued_start_frames.rs. Nothing here is the operator's file.\n{}\n{}\n{}\n{}",
            one("alpha", alpha.port),
            one("beta", beta.port),
            one("gamma", gamma.port),
            one("delta", delta.port),
        ),
    )
    .expect("the providers file");

    // =========================================================================
    // A. The three frames a `leticode_start` queues, arriving on a session that is not open.
    // =========================================================================
    let cfg = session_cfg(&scratch, "queued", "alpha", "alpha-1");
    let parts = Parts::load(&cfg).expect("the parts load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let registry = Registry::new();
    registry
        .create(cfg.session_id.clone(), "", Sessions::wiring(&cfg))
        .expect("the daemon's own session");
    let server = serve_registry(registry.clone(), &cfg.socket).expect("the socket binds");
    let mut sessions = Sessions::open_first(&parts, cfg.clone(), registry.clone())
        .expect("the daemon's own session opens");

    let started = "s-started-by-a-seat";
    registry
        .create(started.to_string(), "", Sessions::wiring(&cfg))
        .expect("the session a seat started");
    let hub = registry.get(started).expect("its hub");
    let (mut client, rx) = head_on(&cfg.socket, started, "r722-start");

    // The three frames, in the order `Bridge::start_on` sends them for a queued start
    // (`tools.rs:704`, `:740`, `:768`).
    client
        .slash(0, "models beta/beta-1 turn-end")
        .expect("the queued model line goes out");
    client
        .set_mode(0, "allow-all", false)
        .expect("the queued point frame goes out");
    client.prompt(0, BRIEF).expect("the queued brief goes out");
    until!("the three queued frames to arrive", {
        hub.census().commands >= 3
    });
    let refused = drain(&mut sessions, &hub, started);
    let heard = said(&rx);

    let beta_bodies = beta.sent();
    let alpha_bodies = alpha.sent();
    let requests: Vec<Request> = beta_bodies.iter().map(|b| request(b)).collect();
    eprintln!(
        "A: refused={refused:?}\n   rejected={:?}\n   beta={requests:?}\n   alpha={}\n   warnings={:?}",
        heard.rejected,
        alpha_bodies.len(),
        heard.warnings
    );

    // Nothing was refused. This is the bug: a queued model line and a queued point frame find no
    // open harness and are dropped, while the prompt - which opens one - runs.
    assert!(
        heard.rejected.is_empty(),
        "the daemon rejected a queued start frame: {:?}",
        heard.rejected
    );
    assert!(
        refused.is_empty(),
        "a queued start frame was refused and so lost: {refused:?}\nwarnings: {:?}",
        heard.warnings
    );
    assert!(
        !heard
            .warnings
            .iter()
            .any(|w| w.starts_with("slash_refused") || w.starts_with("mode_set_refused")),
        "a queued start frame was refused: {:?}",
        heard.warnings
    );

    // The brief's turn went to the model the seat named, not to the daemon's default.
    assert!(
        alpha_bodies.is_empty(),
        "the turn ran on the daemon's default door: the model the seat queued was lost"
    );
    assert!(
        !requests.is_empty(),
        "the model the seat queued never got the brief"
    );
    assert_eq!(
        requests[0],
        Request {
            model: "beta-1".to_string(),
            has_brief: true,
        },
        "the first request out is not the model the seat queued carrying the brief it queued"
    );

    // The point the seat asked for is the session's point BEFORE the turn starts, which is what
    // makes it true that no tool could have run under the point the session opened at.
    let mode_set = heard
        .warnings
        .iter()
        .position(|w| w.starts_with("mode_set") && w.contains("allow-all"))
        .unwrap_or_else(|| {
            panic!(
                "the session never moved to the point it was given: {:?}",
                heard.warnings
            )
        });
    let when_turn_started = heard
        .warnings_when_turn_started
        .expect("the head was told the turn started");
    assert!(
        mode_set < when_turn_started,
        "the point landed after the turn started, so a tool could have run under the old one: {:?}",
        heard.warnings
    );
    assert!(heard.turn_ended, "the brief's turn never ended");

    drop(sessions);
    drop(server);

    // =========================================================================
    // B. The brief's first round is refused: the fallback gets the SAME prompt.
    // =========================================================================
    let mut cfg = session_cfg(&scratch, "fallback", "gamma", "gamma-1");
    cfg.fallback = vec!["delta/delta-1".to_string()];
    let parts = Parts::load(&cfg).expect("the parts load");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let registry = Registry::new();
    registry
        .create(cfg.session_id.clone(), "", Sessions::wiring(&cfg))
        .expect("the daemon's own session");
    let server = serve_registry(registry.clone(), &cfg.socket).expect("the socket binds");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");
    let hub = registry.get(&cfg.session_id).expect("its hub");
    let (mut client, rx) = head_on(&cfg.socket, &cfg.session_id, "r722-fallback");

    client.prompt(0, BRIEF).expect("the brief goes out");
    until!("the brief to arrive", hub.census().commands >= 1);
    let refused = drain(&mut sessions, &hub, &cfg.session_id);
    let heard = said(&rx);

    let gamma_bodies = gamma.sent();
    let delta_bodies = delta.sent();
    eprintln!(
        "B: refused={refused:?}\n   gamma={} delta={}\n   warnings={:?}",
        gamma_bodies.len(),
        delta_bodies.len(),
        heard.warnings
    );

    assert!(
        !gamma_bodies.is_empty(),
        "the session never asked the door it was configured on: {:?}",
        heard.warnings
    );
    assert!(
        !delta_bodies.is_empty(),
        "a refused first round never moved the session to the fallback: {refused:?} {:?}",
        heard.warnings
    );
    assert!(
        request(&delta_bodies[0]).has_brief,
        "the fallback's request does not carry the brief the operator sent: {:?}",
        request(&delta_bodies[0])
    );
    assert!(
        heard
            .warnings
            .iter()
            .any(|w| w.starts_with("model_fallback")),
        "the move to the fallback was never said: {:?}",
        heard.warnings
    );

    drop(sessions);
    drop(server);
    let _ = std::fs::remove_dir_all(&scratch);
}
