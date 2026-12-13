//! `task_message` to a child that holds no running place: a parked child is not reopened over the
//! cap, and an idle child is not woken over it either. The message is kept in `pending_intent` and
//! delivered by the same door that delivers a queued child's, once a place frees. A restored
//! child's resume turn takes a place the same way: the daemon that held it went away and its place
//! went with it, so the turn waits for a place and starts when one frees.
//!
//! Fixture notes as `pending_intents.rs` has them: a held stub request means a child that has
//! taken no turn, so a parent with `max_running` of 2 holds two places and the third child is the
//! idle one the message is aimed at.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::leticode_config::WhenFull;
use letibot_harnessd::subagent_record::RecordedSpec;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tokencore::Vocab;
use letibot_tokencore::store::{IntentKind, Store, SubagentRun};
use letibot_tools::NullToolSink;
use letibot_tools::builtins::task::TaskSpec;
use letibot_transcript::{Speaker, ToolCall, ToolOutcome, TranscriptItem, UserPart};
use letibot_turn::Endpoint;

mod support;

use support::canned::Frame;
use support::qwen::a_plain_answer_turn;
use support::stub::{read_request, write_frames, write_props};

const PATIENCE: Duration = support::wait::PATIENCE;

/// The daemon that died and left a child mid-turn, in test 4's record.
const OLD_DAEMON: &str = "d-old-daemon";

/// Two running children per tree. The tests hold both, so every message in them starts with the
/// cap full.
const CAP: usize = 2;

// ---------------------------------------------------------------------------
// The fixtures - `pending_intents.rs`'s, with a cap of two and a per-test `when_full`
// ---------------------------------------------------------------------------

fn config(
    session_id: &str,
    root: &Path,
    endpoint: Endpoint,
    store: &Path,
    when_full: WhenFull,
) -> Config {
    let mut cfg = Config::for_this_box(root);
    cfg.dialect = Dialect::Qwen;
    // The UNCONFINED seat with the delegation trio: `task`, `task_result`, `task_message`.
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    cfg.endpoint = endpoint;
    cfg.http_retries = 0;
    // No outage ladder: `Config::for_this_box` inherits `[provider] endpoint_waits` in MINUTES, so a
    // turn that cannot reach its endpoint would park the test for an hour instead of failing it.
    cfg.endpoint_waits = Vec::new();
    cfg.context_window = Some(32_768);
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.vocab_gguf = support::vocab::gguf();
    cfg.leticode.subagents.max_running = Some(CAP);
    cfg.leticode.subagents.when_full = Some(when_full);
    cfg
}

/// The same, with the child parked early: a child whose place is gone a moment after its turn,
/// which is the state the reopen half of this file stands in.
fn parking_config(session_id: &str, root: &Path, endpoint: Endpoint, store: &Path) -> Config {
    let mut cfg = config(session_id, root, endpoint, store, WhenFull::Queue);
    cfg.child_park_after = Some(Duration::from_millis(300));
    cfg
}

fn parts_for(cfg: &Config) -> Parts {
    let p = Parts::load(cfg).expect("the vocabulary must load");
    *p.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    p
}

fn wiring(cfg: &Config) -> SessionWiring {
    SessionWiring {
        model: cfg.model.clone(),
        dialect: "qwen".into(),
        endpoint: "http://127.0.0.1:1".into(),
        workspace: cfg.workspace.display().to_string(),
    }
}

/// A parent session with the REAL runner, its own hub adopted so the tree looks the way a
/// daemon's does, and the stub's gate so the teardown can open it.
struct Parent {
    harness: Harness,
    registry: Arc<Registry>,
    gate: Arc<Stub>,
}

fn a_parent(session_id: &str, parts: &Parts, cfg: &Config, gate: Arc<Stub>) -> Parent {
    let registry = Registry::new();
    // The store source the daemon installs at startup (`cli.rs`): `resumable` is what reopens a
    // parked child, and it answers from this and nothing else.
    registry
        .set_source(letibot_harnessd::sessions::StoreSessions::open(cfg).expect("a store source"));
    let hub = registry.new_hub(session_id.to_string());
    registry
        .adopt(hub.clone(), session_id.to_string(), wiring(cfg), None)
        .expect("the parent is in the registry");
    let harness =
        Harness::open_with_registry(parts, cfg.clone(), hub, None, None, registry.clone())
            .expect("the parent opens");
    Parent {
        harness,
        registry,
        gate,
    }
}

impl Parent {
    fn call(&self, name: &str, args: serde_json::Value) -> letibot_tools::ToolResult {
        let rt = self.harness.runtime_handle();
        let call = ToolCall {
            id: format!("call_{name}"),
            name: name.to_string(),
            arguments: args.to_string(),
        };
        rt.invoke("t1", &call, &mut NullToolSink)
    }

    fn spawn(&self, prompt: &str) -> String {
        let r = self.call("task", serde_json::json!({"prompt": prompt}));
        match r.outcome {
            ToolOutcome::Backgrounded { handle, .. } => handle,
            other => panic!("`task` did not start a child: {other:?} — {}", r.payload),
        }
    }

    /// `task_message`, answering the runner's own words or its refusal.
    fn message(&self, handle: &str, text: &str) -> Result<String, String> {
        let r = self.call(
            "task_message",
            serde_json::json!({"task": handle, "text": text}),
        );
        match r.outcome {
            ToolOutcome::Ok => Ok(r.payload),
            _ => Err(r.payload),
        }
    }

    fn task_result(&self, handle: &str) -> letibot_tools::ToolResult {
        self.call("task_result", serde_json::json!({"task": handle}))
    }

    fn hub_of(&self, handle: &str) -> Arc<Hub> {
        let began = Instant::now();
        loop {
            if let Some(hub) = self.registry.get(handle) {
                return hub;
            }
            if began.elapsed() >= PATIENCE {
                let state = self.task_result(handle);
                panic!(
                    "`{handle}` was spawned and never entered the registry — the child says: {}",
                    state.payload
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The tree is DRAINED at the end of a test — a child thread still inside libllama when `exit()`
/// finalizes it is a SIGSEGV after every test passed.
impl Drop for Parent {
    fn drop(&mut self) {
        // `answer_everything`, not `release(usize::MAX)`: `release` pushes every index below its
        // argument into the answered list, so `usize::MAX` is an O(n²) spin that never returns.
        self.gate.answer_everything();
        self.registry.close();
        if !self.harness.wait_for_children(PATIENCE) && !std::thread::panicking() {
            panic!("the tree still had a subagent thread after {PATIENCE:?} of waiting");
        }
    }
}

// --- the child's log, the store, and the stub ------------------------------------------------

fn user_rows(hub: &Hub) -> Vec<(Speaker, String)> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => match &**item {
                TranscriptItem::User { speaker, parts } => Some((
                    speaker.clone(),
                    parts
                        .iter()
                        .filter_map(|p| match p {
                            UserPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                )),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The assistant's own answers, which is how a turn that RAN is told from one that was merely
/// queued.
fn answers(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => match &**item {
                TranscriptItem::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// (open, delivered) message intents the store holds for one child, as `pending_intents.rs`
/// reads them.
fn intents(path: &Path, child: &str) -> (usize, usize) {
    let store = Store::open(path).expect("the store opens for the intent read");
    let open = store
        .open_intents(child, IntentKind::Message)
        .expect("the open intents")
        .len();
    let all = store
        .intents_of(child)
        .expect("the intents")
        .into_iter()
        .filter(|i| i.kind == "message")
        .collect::<Vec<_>>();
    (open, all.iter().filter(|i| i.delivered()).count())
}

// --- the stub -------------------------------------------------------------------------------

/// A model that answers on a gate and keeps every request it was asked (`pending_intents.rs`'s,
/// which is how a place is HELD: a request the gate has not answered leaves that child in its
/// turn, and a child in its turn holds a running place).
struct Stub {
    endpoint: Endpoint,
    shared: Arc<Gate>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct Gate {
    inner: Mutex<Inner>,
    cv: Condvar,
}

#[derive(Default)]
struct Inner {
    bodies: Vec<String>,
    /// The requests the gate has been raised for, by index: a held request is answered only when
    /// its own index is in here, so a test can free ONE child's turn whatever order they arrived in.
    answered: Vec<usize>,
    /// The teardown's gate: every request, the ones not made yet too.
    all: bool,
}

impl Stub {
    /// `requests` is how many turns the stub will serve at all; every one is held until
    /// `release` raises the gate past it.
    fn held(scripts: Vec<Vec<Frame>>, requests: usize) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Gate {
            inner: Mutex::new(Inner::default()),
            cv: Condvar::new(),
        });
        let mine = shared.clone();
        let scripts = Arc::new(scripts);
        let handle = std::thread::spawn(move || {
            let mut i = 0usize;
            while i < requests {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let (line, body) = read_request(stream.try_clone().expect("clone the socket"));
                // `/props` is not a turn: a spawn asks the parent's endpoint for its window.
                if line.starts_with("GET ") {
                    let _ = write_props(stream);
                    continue;
                }
                {
                    let mut g = mine.inner.lock().unwrap();
                    g.bodies.push(body);
                    mine.cv.notify_all();
                }
                // One thread per held request: each child's turn is answered on its own, so a gate
                // held for the first does not keep the second child's request out of `bodies`.
                let gate = mine.clone();
                let frames = scripts.clone();
                let mine_at = i;
                std::thread::spawn(move || {
                    {
                        let mut g = gate.inner.lock().unwrap();
                        while !g.all && !g.answered.contains(&mine_at) {
                            g = gate.cv.wait(g).unwrap();
                        }
                    }
                    let _ = write_frames(stream, &frames[mine_at % frames.len()]);
                });
                i += 1;
            }
        });
        Stub {
            endpoint: Endpoint::new(addr.ip().to_string(), addr.port()),
            shared,
            handle: Some(handle),
        }
    }

    fn endpoint(&self) -> Endpoint {
        self.endpoint.clone()
    }

    /// How many turns have ARRIVED, answered or not — which is how a test says a child asked
    /// the model nothing.
    fn arrived(&self) -> usize {
        self.shared.inner.lock().unwrap().bodies.len()
    }

    fn wait_for_requests(&self, n: usize) -> bool {
        let began = Instant::now();
        let mut g = self.shared.inner.lock().unwrap();
        while g.bodies.len() < n {
            if began.elapsed() > PATIENCE {
                return false;
            }
            let (guard, _) = self
                .shared
                .cv
                .wait_timeout(g, Duration::from_millis(20))
                .unwrap();
            g = guard;
        }
        true
    }

    /// Answer the turn whose prompt carries this text, and no other: the way a test frees ONE named
    /// child's place whatever order the children's requests arrived in.
    fn release_carrying(&self, vocab: &Vocab, text: &str) {
        let mut g = self.shared.inner.lock().unwrap();
        let mine: Vec<usize> = g
            .bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| told(&prompt_in(body, vocab), text))
            .map(|(i, _)| i)
            .collect();
        for i in mine {
            if !g.answered.contains(&i) {
                g.answered.push(i);
            }
        }
        self.shared.cv.notify_all();
    }

    /// Open the gate for everything: the teardown's, so no child is left inside a held turn.
    fn answer_everything(&self) {
        let mut g = self.shared.inner.lock().unwrap();
        g.all = true;
        self.shared.cv.notify_all();
    }

    /// What the model was handed for request `n`, detokenized.
    fn prompt_of(&self, n: usize, vocab: &Vocab) -> String {
        prompt_in(&self.shared.inner.lock().unwrap().bodies[n], vocab)
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.answer_everything();
        if let Some(h) = self.handle.take() {
            drop(h);
        }
    }
}

/// The prompt a held request carried, detokenized.
fn prompt_in(body: &str, vocab: &Vocab) -> String {
    let json: serde_json::Value =
        serde_json::from_str(body).unwrap_or_else(|e| panic!("a request is JSON: {e}"));
    let ids: Vec<u32> = json["prompt"]
        .as_array()
        .unwrap_or_else(|| panic!("a request carries a prompt: {}", body.len()))
        .iter()
        .map(|v| v.as_u64().expect("a token id") as u32)
        .collect();
    vocab
        .detokenize(&ids, true)
        .unwrap_or_else(|e| panic!("a request's ids decode: {e}"))
}

/// The scratch directory, kept short so a room socket and a store path fit in `SUN_LEN`.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root()
            .join(format!("lbt-cap-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the scratch directory is made");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Two children whose every request is HELD: they have taken no turn, so each holds one running
/// place and the tree is at its cap of two. A third child is therefore the one with no place and
/// no turn, which is what a message between turns is aimed at.
fn a_tree_at_its_cap(
    tag: &str,
    cfg_for: impl Fn(&str, &Path, Endpoint, &Path) -> Config,
    scripts_for: impl Fn(&Vocab) -> Vec<Vec<Frame>>,
) -> (TempDir, Parent, Parts, Arc<Stub>) {
    let dir = TempDir::new(tag);
    let path = dir.path().join("sessions.db");
    let parent_id = format!("s-parent-{tag}");
    let probe = config(
        &parent_id,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        WhenFull::Queue,
    );
    let parts = parts_for(&probe);
    let stub = Arc::new(Stub::held(scripts_for(&parts.vocab), 8));
    let cfg = cfg_for(&parent_id, dir.path(), stub.endpoint(), &path);
    let parent = a_parent(&parent_id, &parts, &cfg, stub.clone());
    (dir, parent, parts, stub)
}

/// What `task_result` says about a child, read at once (`timeout_ms: 0`).
fn result_words(parent: &Parent, child: &str) -> String {
    parent
        .call(
            "task_result",
            serde_json::json!({"task": child, "timeout_ms": 0}),
        )
        .payload
}

/// A child whose turn is in flight: the words `task_result` uses for one it could not answer for.
fn in_a_turn(parent: &Parent, child: &str) -> bool {
    result_words(parent, child).contains("has not answered yet")
}

/// A child the caps left without a running place, which `task_result` says in its own words.
fn waits_for_a_place(parent: &Parent, child: &str) -> bool {
    let said = result_words(parent, child);
    said.contains("queued") && said.contains("[subagents]")
}

/// Whether any turn the model has been handed so far carries this text.
fn asked(stub: &Stub, vocab: &Vocab, text: &str) -> bool {
    (0..stub.arrived()).any(|i| told(&stub.prompt_of(i, vocab), text))
}

/// Whether `prompt` carries `text` as the PARENT's own row — `[parent] <text>` — and not merely as
/// a substring of the session's standing prompt. A whole-prompt `contains` is not a test of what a
/// child was told: `hold a` is a phrase this tree's own system prompt holds too, so `contains`
/// answered yes for every child in the tree and freed the holder nobody aimed at.
fn told(prompt: &str, text: &str) -> bool {
    let want = format!("[parent] {text}");
    prompt.lines().any(|line| {
        let line = line.trim_end();
        line == want
            || line
                .strip_prefix(&want)
                .is_some_and(|rest| rest.starts_with('<'))
    })
}

// ---------------------------------------------------------------------------
// 1. an idle child's message waits for a place, and is delivered when one frees
// ---------------------------------------------------------------------------

#[test]
fn a_message_to_an_idle_child_waits_for_a_place_and_is_delivered_when_one_frees() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (dir, parent, parts, stub) = a_tree_at_its_cap(
        "idle",
        |id, root, ep, store| config(id, root, ep, store, WhenFull::Queue),
        // In the order the requests arrive: the child's own first turn, the two holders that fill
        // the cap, then the turn the message earns the idle child back.
        |vocab| {
            vec![
                spoken_turn(vocab, "answered and idle"),
                spoken_turn(vocab, "holding one"),
                spoken_turn(vocab, "holding two"),
                spoken_turn(vocab, "the message is read"),
            ]
        },
    );
    let path = dir.path().join("sessions.db");
    // A child that has ANSWERED and not parked: live, between turns, and no longer holding a place.
    // This is the idle child a message starts a turn of.
    let idle = parent.spawn("the one that answers");
    assert!(
        stub.wait_for_requests(1),
        "the idle child takes its own turn first"
    );
    stub.release_carrying(&parts.vocab, "the one that answers");
    let ended = Instant::now();
    while in_a_turn(&parent, &idle) && ended.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !in_a_turn(&parent, &idle),
        "`{idle}` answered, which gives its running place back: {}",
        result_words(&parent, &idle)
    );

    // Two more children take the two places, and hold them.
    let first = parent.spawn("hold one");
    let second = parent.spawn("hold two");
    assert!(
        stub.wait_for_requests(3),
        "both holders must be in their turn before the cap counts"
    );

    // The message: a live child with no turn and no place, in a tree at its cap.
    let said = parent
        .message(&idle, "carry on with the second half")
        .expect("a waiting message is an answer, not a refusal");
    assert!(
        said.contains("waits") || said.contains("waiting"),
        "the answer must say the message waits: {said}"
    );
    assert!(said.contains("running place"), "and say why: {said}");
    assert_eq!(
        intents(&path, &idle),
        (1, 0),
        "the message is kept in the store, unspent"
    );
    // Nothing new has reached the model: the three turns already taken are the only requests.
    assert_eq!(
        stub.arrived(),
        3,
        "a message that waits asks the model nothing"
    );

    // A place frees: exactly the first holder's turn is answered, so the other's place is untouched.
    stub.release_carrying(&parts.vocab, "hold one");
    let freed = Instant::now();
    while in_a_turn(&parent, &first) && freed.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !in_a_turn(&parent, &first),
        "`{first}`'s turn ended, which frees its place: {}",
        result_words(&parent, &first)
    );
    assert!(
        in_a_turn(&parent, &second),
        "the other holder kept its place, which is what makes this a full tree: {}",
        result_words(&parent, &second)
    );

    // The waiting message takes the freed place and starts the idle child's turn on it.
    let began = Instant::now();
    while !asked(&stub, &parts.vocab, "carry on with the second half") && began.elapsed() < PATIENCE
    {
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        asked(&stub, &parts.vocab, "carry on with the second half"),
        "the message's turn reaches the model once a place frees (it asked {} time(s))",
        stub.arrived()
    );
    let spent = Instant::now();
    while intents(&path, &idle) != (0, 1) && spent.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(40));
    }
    assert_eq!(
        intents(&path, &idle),
        (0, 1),
        "the message is spent once, exactly as a queued child's is"
    );

    // And it is a ROW of the child's own conversation, as its parent's words.
    let child = parent.hub_of(&idle);
    let said = Instant::now();
    while !user_rows(&child)
        .iter()
        .any(|(_, text)| text.contains("carry on with the second half"))
        && said.elapsed() < PATIENCE
    {
        std::thread::sleep(Duration::from_millis(40));
    }
    let rows = user_rows(&child);
    assert!(
        rows.iter().any(|(speaker, text)| *speaker == Speaker::Agent
            && text.contains("carry on with the second half")),
        "the message reached `{idle}` as a row; its log says {rows:?}"
    );

    // The other child's held turn is untouched by all of this: `second` holds the tree's only
    // other place.
}

// ---------------------------------------------------------------------------
// 2. a parked child is not reopened over the cap
// ---------------------------------------------------------------------------

#[test]
fn a_message_to_a_parked_child_waits_for_a_place_before_it_reopens_it() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (dir, parent, parts, stub) = a_tree_at_its_cap(
        "parked",
        parking_config,
        // In the order the requests arrive: the parked child's first turn, the two holders that
        // fill the cap, then the turn the message earns the parked child back.
        |vocab| {
            vec![
                spoken_turn(vocab, "parked and settled"),
                spoken_turn(vocab, "holding one"),
                spoken_turn(vocab, "holding two"),
                spoken_turn(vocab, "reopened on the message"),
            ]
        },
    );
    let path = dir.path().join("sessions.db");
    // The parked child gets its turn FIRST, so it is request 0 and the two holders follow.
    let parked = parent.spawn("the one that parks");
    let child = parent.hub_of(&parked);
    assert!(
        stub.wait_for_requests(1),
        "the child that parks must be in its turn"
    );
    stub.release_carrying(&parts.vocab, "the one that parks");
    {
        let began = Instant::now();
        loop {
            if parent.registry.get(&parked).is_none() {
                break;
            }
            assert!(began.elapsed() < PATIENCE, "`{parked}` never parked");
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    assert!(
        answers(&child)
            .iter()
            .any(|a| a.contains("parked and settled")),
        "the child settled and then parked; its log says {:?}",
        answers(&child)
    );

    // Two more children take the two places, and hold them.
    let holder_a = parent.spawn("hold a");
    let holder_b = parent.spawn("hold b");
    assert!(
        stub.wait_for_requests(3),
        "both holders must be in their turn before the cap counts"
    );
    assert!(
        asked(&stub, &parts.vocab, "hold a"),
        "the first holder is in its turn"
    );

    // The message must not reopen it while the cap is full.
    let said = parent
        .message(&parked, "the follow-up the parked child waits for")
        .expect("a waiting message is an answer, not a refusal");
    assert!(
        said.contains("reopens") || said.contains("reopened"),
        "the answer says the child is not reopened: {said}"
    );
    assert!(said.contains("running place"), "and why: {said}");
    assert_eq!(
        intents(&path, &parked),
        (1, 0),
        "the message is kept in the store, unspent"
    );
    assert_eq!(
        stub.arrived(),
        3,
        "a message to a parked child asks the model nothing"
    );
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        parent.registry.get(&parked).is_none(),
        "a parked child at a full cap stays parked — nothing was reopened. arrived {}, holder_a in a turn {}, holder_b in a turn {}, parked says: {}",
        stub.arrived(),
        in_a_turn(&parent, &holder_a),
        in_a_turn(&parent, &holder_b),
        result_words(&parent, &parked)
    );
    assert!(
        asked(&stub, &parts.vocab, "hold b"),
        "the second holder is in its turn too"
    );

    // A place frees: exactly the first holder's turn is answered.
    stub.release_carrying(&parts.vocab, "hold a");
    let freed = Instant::now();
    while in_a_turn(&parent, &holder_a) && freed.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !in_a_turn(&parent, &holder_a),
        "`{holder_a}`'s turn ended, which frees its place: {}",
        result_words(&parent, &holder_a)
    );
    assert!(
        in_a_turn(&parent, &holder_b),
        "the other holder kept its place: {}",
        result_words(&parent, &holder_b)
    );

    // The parked child is reopened ON the message once the place frees — and not before, which is
    // the whole of this test. Its turn is not seen here: a reopened child's session is served by the
    // daemon's session server, and this fixture is a registry with no server; test 1 is the one that
    // shows a waiting message's turn reaching the model.
    let reopened = parent.hub_of(&parked);
    assert!(
        !result_words(&parent, &parked).contains("is parked"),
        "the child is back on the place the message waited for: {}",
        result_words(&parent, &parked)
    );
    assert!(
        !reopened.is_closed(),
        "and its session is open again, which is what a delivery needs"
    );
    // Nothing has read it, so the row is still unspent: a turn consumes it, and no turn has run.
    assert_eq!(
        intents(&path, &parked),
        (1, 0),
        "the message waits on a child that has not started its turn"
    );
}

// ---------------------------------------------------------------------------
// 3. `when_full = refuse` says so before writing anything
// ---------------------------------------------------------------------------

#[test]
fn a_message_refused_by_when_full_refuse_sends_nothing_and_writes_no_row() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (dir, parent, parts, stub) = a_tree_at_its_cap(
        "refuse",
        |id, root, ep, store| config(id, root, ep, store, WhenFull::Refuse),
        |vocab| {
            vec![
                spoken_turn(vocab, "answered and idle"),
                spoken_turn(vocab, "a"),
                spoken_turn(vocab, "b"),
            ]
        },
    );
    let path = dir.path().join("sessions.db");
    // An idle child: it answered, so its running place went back, and it is live with no turn.
    let idle = parent.spawn("the one that answers");
    assert!(
        stub.wait_for_requests(1),
        "the child takes its own turn first"
    );
    stub.release_carrying(&parts.vocab, "the one that answers");
    let ended = Instant::now();
    while in_a_turn(&parent, &idle) && ended.elapsed() < PATIENCE {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!in_a_turn(&parent, &idle));
    // Two holders take the two places.
    let first = parent.spawn("first hold");
    let _second = parent.spawn("second hold");
    assert!(
        stub.wait_for_requests(3),
        "both holders must be in their turn before the cap counts"
    );

    let said = parent
        .message(&idle, "this one is refused")
        .expect_err("with `when_full = refuse` the message is refused, not queued");
    assert!(
        said.contains("Nothing was sent"),
        "the refusal says nothing left: {said}"
    );
    assert!(
        said.contains(&idle),
        "and names the child it was aimed at: {said}"
    );
    assert_eq!(
        intents(&path, &idle),
        (0, 0),
        "a refused message writes no `pending_intent` row at all"
    );
    assert_eq!(
        stub.arrived(),
        3,
        "and starts no turn: the model was asked nothing"
    );
    assert!(in_a_turn(&parent, &first));
}

// ---------------------------------------------------------------------------
// 4. a restored child's turn waits for a place, and starts when one frees
// ---------------------------------------------------------------------------

#[test]
fn a_restored_child_waits_for_a_place_and_starts_when_one_frees() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    const PARENT: &str = "s-parent-of-the-restored";
    let dir = TempDir::new("restore");
    let path = dir.path().join("sessions.db");
    let probe = config(
        PARENT,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        WhenFull::Queue,
    );
    let parts = parts_for(&probe);
    // Every request is held: the two children spawned below keep their places, which is the
    // whole point of the assertion that follows.
    let stub = Arc::new(Stub::held(
        (0..4)
            .map(|_| spoken_turn(&parts.vocab, "still going"))
            .collect(),
        4,
    ));
    let cfg = config(PARENT, dir.path(), stub.endpoint(), &path, WhenFull::Queue);
    let parent = a_parent(PARENT, &parts, &cfg, stub.clone());

    // The cap is full when `task_resume` asks for the dead child back.
    let first = parent.spawn("first hold");
    let second = parent.spawn("second hold");
    assert!(
        stub.wait_for_requests(2),
        "both holders must be in their turn before the cap counts"
    );
    // The daemon that died, and the child it left mid-turn.
    let store = Store::open(&path).expect("the store opens");
    old_daemon_stopped(&store);
    let dead = format!("{PARENT}-sub-restored");
    store
        .put_subagent_run(&SubagentRun {
            child_id: dead.clone(),
            parent_id: PARENT.to_string(),
            state: "running".into(),
            prompt: "what the dead child was doing".into(),
            spec_json: RecordedSpec::of(&TaskSpec::default()).to_json(),
            instance: OLD_DAEMON.to_string(),
            resumes: 0,
            outcome: None,
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: 1,
            updated_ms: 1,
        })
        .expect("the child's run is recorded");

    let r = parent.call("task_resume", serde_json::json!({"task": &dead}));
    assert!(
        matches!(r.outcome, ToolOutcome::Backgrounded { .. }),
        "a restore is accepted at once and takes its place when there is one: {:?} — {}",
        r.outcome,
        r.payload
    );
    // The place its old daemon held went with that daemon, so this is a NEW running child as far as
    // the cap is concerned: it waits, and says so, instead of counting over the cap.
    assert!(
        waits_for_a_place(&parent, &dead),
        "the restored child waits for a place; `task_result` says: {}",
        result_words(&parent, &dead)
    );
    assert_eq!(
        stub.arrived(),
        2,
        "a child with no place asks the model nothing"
    );
    assert!(in_a_turn(&parent, &first));
    assert!(in_a_turn(&parent, &second));

    // One holder finishes. Its place goes to the child waiting for it, and that turn arrives.
    stub.release_carrying(&parts.vocab, "first hold");
    let began = Instant::now();
    while !asked(&stub, &parts.vocab, "what the dead child was doing") && began.elapsed() < PATIENCE
    {
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        asked(&stub, &parts.vocab, "what the dead child was doing"),
        "the restored child starts when a place frees (it asked {} time(s))",
        stub.arrived()
    );
}

/// The previous daemon's life: started a minute before it stopped, stopped a minute before now.
fn old_daemon_stopped(store: &Store) {
    let now = letibot_sessionlog::registry::now_ms();
    store.life_started(OLD_DAEMON, now - 120_000).unwrap();
    store.life_stopped(OLD_DAEMON, now - 60_000).unwrap();
}

// ---------------------------------------------------------------------------
// Scripts
// ---------------------------------------------------------------------------

/// One plain answer, spoken in the child's own words.
fn spoken_turn(vocab: &Vocab, answer: &str) -> Vec<Frame> {
    a_plain_answer_turn(vocab, "", answer, 0)
}
