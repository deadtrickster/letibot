//! What a request CARRIES, on a door the operator hosts: `prompt_cache_key` is the session's id, and
//! the session is the conversation it belongs to, not the process that is running it.
//!
//! A router in front of a fleet keys on this, so the three things that must not move it are the ones
//! this file measures at the wire: a restart of the daemon (a new process, a new provider, a new
//! engine - the same session), a compaction (a new transcript, a summary turn, the same session), and
//! which session made the request (a child's own id, never its parent's). Every assertion reads the
//! body the loopback door was SENT.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::harness::Harness;
use letibot_harnessd::turn_tail::{Bare, Door, run_turn};
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};
use letibot_tokencore::store::Store;

/// The prompt a session is opened with. A marker, so a failure names the turn it was in.
const PROMPT: &str = "marker: the operator's own question";

/// The subtask the model hands a child, and the words only the child's prompt carries.
const SUBTASK: &str = "marker: this child is the one\ncount the files and report";

/// The answer every request gets. The eight sections of a record, because one of the requests this
/// file measures IS a summary turn: a compaction runs on this door, and its answer has to be one.
const SUMMARY: &str = "## Objective\n- measure the key\n## Work done\n- nothing yet\n\
                       ## Decisions\n- none\n## Open\n- none\n## Files\n- none\n\
                       ## Next\n- none\n## Questions\n- none\n";

/// A chat-completions door on loopback. Its first request is answered with a `task` call (when the
/// test asks for one) and every request with [`SUMMARY`]; every body is kept.
struct Stub {
    url: String,
    bodies: Arc<Mutex<Vec<serde_json::Value>>>,
    asked: Arc<AtomicUsize>,
}

impl Stub {
    /// A door that answers every round with [`SUMMARY`].
    fn plain() -> Stub {
        Stub::start(false)
    }

    /// A door whose FIRST round asks for a child, and whose rounds after it answer.
    fn with_a_task_call() -> Stub {
        Stub::start(true)
    }

    fn start(task_first: bool) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let bodies: Arc<Mutex<Vec<serde_json::Value>>> = Default::default();
        let asked = Arc::new(AtomicUsize::new(0));
        let kept = bodies.clone();
        let counted = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let _ = answer(stream, task_first, &kept, &counted);
            }
        });
        Stub {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            bodies,
            asked,
        }
    }

    /// Every body this door was sent, in arrival order.
    fn bodies(&self) -> Vec<serde_json::Value> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The `prompt_cache_key` of every round, in arrival order.
    fn keys(&self) -> Vec<String> {
        self.bodies()
            .iter()
            .map(
                |b| match b.get("prompt_cache_key").and_then(|k| k.as_str()) {
                    Some(k) => k.to_string(),
                    None => format!("<none in {b}>"),
                },
            )
            .collect()
    }
}

/// Drain one request and answer it: a `task` tool call to the first ROUND, the record to every
/// other. A round is a `POST` that carries a body - the door is also asked for its `/props` (a
/// `GET` with none), which is not a turn and must not take the first round's answer.
fn answer(
    mut s: TcpStream,
    task_first: bool,
    bodies: &Mutex<Vec<serde_json::Value>>,
    asked: &AtomicUsize,
) -> std::io::Result<()> {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    let mut want: Option<usize> = None;
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if want.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let len = acc[..at]
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = String::from_utf8_lossy(line);
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            want = Some(at + 4 + len);
        }
        if let Some(total) = want
            && acc.len() >= total
        {
            break;
        }
    }
    // The body is what the request CARRIED: parsed, so a key is read rather than searched for.
    let start = acc
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|at| at + 4)
        .unwrap_or(acc.len());
    let round = !acc[start..].is_empty();
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&acc[start..]) {
        bodies.lock().unwrap_or_else(|e| e.into_inner()).push(v);
    }
    // Only a round is counted, and only a round can be the first one: the door's own `/props` is a
    // `GET` with no body, and it arrives before any turn does.
    let task_call = round && task_first && asked.fetch_add(1, Ordering::SeqCst) == 0;

    let mut frames = String::new();
    if task_call {
        let args = serde_json::json!({"prompt": SUBTASK}).to_string();
        frames.push_str(&format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_child", "type": "function",
                "function": {"name": "task", "arguments": args},
            }]}}]})
        ));
        frames.push_str(&format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]})
        ));
    } else {
        for line in SUMMARY.lines() {
            frames.push_str(&format!(
                "data: {}\n\n",
                serde_json::json!({"choices": [{"delta": {"content": format!("{line}\n")}}]})
            ));
        }
        frames.push_str(&format!(
            "data: {}\n\n",
            serde_json::json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})
        ));
    }
    frames.push_str("data: [DONE]\n\n");
    write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{frames}",
        frames.len()
    )?;
    s.flush()
}

/// One session of this file: the byte vocabulary, one `hosting = "self"` door on `url`, and no
/// operator file of its own to consult.
fn config(scratch: &std::path::Path, session: &str, door: &str) -> Config {
    let ws = scratch.join(format!("ws-{}", session.replace(['/', '#'], "-")));
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.dialect = Dialect::Qwen;
    // `leticode`: unconfined, and it names `task`/`task_result` so a child can be started at all.
    // `coder` names them too and refuses to open on a Mac, which would measure an absent boundary.
    cfg.seat = Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // No wall: one of the requests this file measures is a compaction's, and the compaction is the
    // one `/compact` asks for rather than one a count decided. The window is huge because the byte
    // vocabulary makes message zero (the system prompt and the tool schemas) ~70 000 of its units,
    // and a window smaller than that refuses to compact at all.
    cfg.auto_compact = false;
    cfg.context_window = Some(8_000_000);
    cfg.http_retries = 0;
    cfg.store = Some(scratch.join("sessions.db"));
    cfg.session_id = session.to_string();
    cfg.provider = Some(ProviderConfig {
        name: door.to_string(),
        model: Some("m".to_string()),
        api_key: None,
        thinking: false,
    });
    cfg.providers_file = Some(scratch.join("letibot/providers.toml"));
    cfg
}

fn wiring(cfg: &Config) -> SessionWiring {
    SessionWiring {
        model: cfg.model.clone(),
        dialect: "qwen".into(),
        endpoint: "http://127.0.0.1:1".into(),
        workspace: cfg.workspace.display().to_string(),
    }
}

/// A session opened the way a daemon opens one: its own hub, adopted into a registry.
fn opened(parts: &Parts, cfg: &Config, registry: &Arc<Registry>) -> Harness {
    let hub = registry.new_hub(cfg.session_id.clone());
    registry
        .adopt(hub.clone(), cfg.session_id.clone(), wiring(cfg), None)
        .expect("the session is in the registry");
    Harness::open_with_registry(parts, cfg.clone(), hub, None, None, Arc::clone(registry))
        .expect("the session opens")
}

/// One operator prompt, through the door a head's Enter takes.
fn say(h: &mut Harness, text: &str) {
    run_turn(h, &mut Bare, Door::Prompt, |h| {
        h.submit_operator(text).map(Some)
    })
    .expect("a spoken turn always runs")
    .expect("the turn runs");
}

/// The one place this file's operators are written: `~/.config/letibot` is the operator's own, and
/// a key in it must not decide what a test seats.
fn providers_file(scratch: &std::path::Path, door: &str, url: &str) {
    let dir = scratch.join("letibot");
    std::fs::create_dir_all(&dir).expect("the config dir");
    std::fs::write(
        dir.join("providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/self_hosted_key.rs. Nothing here is the \
             operator's file.\n\
             [provider.{door}]\nprotocol = \"chat-completions\"\nkey = \"sk-not-used\"\n\
             model = \"m\"\nwindow = 131072\nhosting = \"self\"\nurl = \"{url}\"\n"
        ),
    )
    .expect("providers.toml");
}

/// The parent's child handle, read off the transcript the parent's own `task` call left: the
/// production record, not a fixture's note.
fn spawned(h: &Harness) -> Option<String> {
    use letibot_transcript::{ToolOutcome, TranscriptItem};
    h.items().iter().find_map(|i| match i {
        TranscriptItem::ToolResult {
            name,
            outcome: ToolOutcome::Backgrounded { handle, .. },
            ..
        } if name == "task" => Some(handle.clone()),
        _ => None,
    })
}

/// Every tool result the session holds, as one line each: what a refusal or a done-in-process
/// answer says instead of a child's handle.
fn results(h: &Harness) -> Vec<String> {
    use letibot_transcript::TranscriptItem;
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::ToolResult {
                name,
                outcome,
                payload,
                ..
            } => Some(format!("{name}: {outcome:?} {payload}")),
            _ => None,
        })
        .collect()
}

/// The ring the daemon's own queue carries for a session: what a child's ending wakes, and the one
/// fact that says the child has finished its turn.
fn woken(registry: &Registry, who: &str, patience: Duration) -> bool {
    let began = Instant::now();
    while began.elapsed() < patience {
        match registry.next_work_until(Some(Instant::now() + Duration::from_millis(50))) {
            WorkOrIdle::Work(Work::Woken(id)) if id == who => return true,
            WorkOrIdle::Work(_) | WorkOrIdle::Idle | WorkOrIdle::Closed => {}
        }
    }
    false
}

/// Every fact this file measures, on one registry and one `Parts`: a daemon, its sessions and its
/// children all open the same way, and the env is set once before any of them starts.
#[test]
fn a_self_hosted_door_keys_on_the_session_across_a_restart_a_compaction_and_a_child() {
    // The operator's own config home and keys must not decide any of this: point them at a scratch
    // directory before any thread that reads config exists.
    let scratch = letibot_sessionlog::testing::scratch("letibot-self-hosted-key");
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this binary has ONE test, and these are set before the threads below start.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
    }

    // ── 1 and 2. The same session across a restart and a compaction ───────────────────────────
    let door = Stub::plain();
    providers_file(&scratch, "fleet", &door.url);
    let alpha = "s-key-alpha";
    let cfg = config(&scratch, alpha, "fleet");
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no model file");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    let registry = Registry::new();
    let mut h = opened(&parts, &cfg, &registry);
    say(&mut h, PROMPT);
    // The value everything below is compared against: what the door was sent on an ordinary turn.
    let first = door.keys();
    assert_eq!(
        first,
        vec![alpha.to_string()],
        "the turn's own request carries the session's id: {first:?}"
    );
    let before = first[0].clone();

    // ── 2. A compaction of that same session: the summary turn names it too ───────────────────
    let summary = h.compact();
    assert!(
        summary.is_ok(),
        "the door's answer is a record: {summary:?}"
    );
    let after_the_summary = door.keys();
    assert_eq!(
        after_the_summary.len(),
        2,
        "the summary turn is one more round: {after_the_summary:?}"
    );
    assert_eq!(
        after_the_summary[1], before,
        "the summary turn names the very session it is folding - a compaction is not a \
         conversation: {after_the_summary:?}"
    );
    say(&mut h, PROMPT);
    let after_the_fold = door.keys();
    assert_eq!(
        after_the_fold[2], before,
        "and the turn after the fold carries the key it carried before it, on a transcript it \
         did not have then: {after_the_fold:?}"
    );
    assert!(
        h.transcript_id() != format!("{alpha}#t0"),
        "the compaction did fork, so the key survived a new transcript: {}",
        h.transcript_id()
    );

    // ── 1. A restart: a new process's provider, engine and hub, the same session ──────────────
    drop(h);
    registry.close();
    let registry = Registry::new();
    let parts = Parts::load(&cfg).expect("the same vocabulary");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let mut h = opened(&parts, &cfg, &registry);
    say(&mut h, PROMPT);
    let after_the_restart = door.keys();
    assert_eq!(
        after_the_restart.len(),
        4,
        "the reopened session is one more round: {after_the_restart:?}"
    );
    assert_eq!(
        after_the_restart[3], before,
        "a restart of the daemon does not move the key: a new process, a new provider, a new \
         engine, and the same session's id"
    );

    // ── 3. Two sessions are two keys ─────────────────────────────────────────────────────────
    let beta = "s-key-beta";
    let cfg_beta = config(&scratch, beta, "fleet");
    let parts_beta = Parts::load(&cfg_beta).expect("the same vocabulary");
    *parts_beta.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let mut h_beta = opened(&parts_beta, &cfg_beta, &registry);
    say(&mut h_beta, PROMPT);
    let keys = door.keys();
    let beta_key = keys.last().expect("the second session's round");
    assert_eq!(
        beta_key, beta,
        "the second session's request names itself: {keys:?}"
    );
    assert_ne!(
        beta_key, &before,
        "two conversations are two cache keys: {keys:?}"
    );
    drop(h_beta);
    drop(h);
    registry.close();

    // ── 4. A child's request carries the CHILD's id ──────────────────────────────────────────
    let family = Stub::with_a_task_call();
    providers_file(&scratch, "fleet", &family.url);
    let parent = "s-key-parent";
    let cfg = config(&scratch, parent, "fleet");
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no model file");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let registry = Registry::new();
    let mut h = opened(&parts, &cfg, &registry);
    say(&mut h, PROMPT);
    let Some(child) = spawned(&h) else {
        panic!(
            "the model's first round asked for a child, and what the session holds is {:?}",
            results(&h)
        );
    };
    assert!(
        woken(&registry, parent, Duration::from_secs(60)),
        "the child answered and its parent was woken - nothing else says the child's turn is over"
    );

    let keys = family.keys();
    let strangers: Vec<&String> = keys.iter().filter(|k| **k != parent).collect();
    assert_eq!(
        strangers.len(),
        1,
        "the child's own request, and no other session's: {keys:?}"
    );
    assert_eq!(
        strangers[0], &child,
        "a subagent's request carries the child's id, which is the handle its parent was given: \
         {keys:?}"
    );
    assert!(
        keys.iter().any(|k| k == parent),
        "and the parent's own rounds carry the parent's: {keys:?}"
    );
    for key in &keys {
        assert!(
            !key.starts_with("letibot-"),
            "no instance name on a door we host: {keys:?}"
        );
    }

    // The child's id is a SESSION, and its parent's: the id in the key is a conversation, not a
    // number the provider minted.
    let row = Store::open(&scratch.join("sessions.db"))
        .expect("the store")
        .session(strangers[0])
        .expect("the child's row is readable")
        .expect("the child has a row");
    assert_eq!(
        row.parent_session_id.as_deref(),
        Some(parent),
        "the id the child's request carried is the child's own session"
    );

    let _ = h.stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(
        h.wait_for_children(Duration::from_secs(30)),
        "the child's thread ends once it is stopped"
    );
    drop(h);
    registry.close();
    assert!(
        family.asked.load(Ordering::SeqCst) >= 3,
        "the parent's two rounds and the child's one all reached the door"
    );
}
