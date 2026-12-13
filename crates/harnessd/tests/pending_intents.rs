//! Pending intents, the message family: what a parent says to a child that cannot hear it yet is
//! kept in the store (`pending_intent`) and delivered once - after the brief of a child that was
//! queued, after the restart notice of a child whose daemon died mid-turn - and dropped, with the
//! sender told, when the child is withdrawn before it starts. A running child's message is as it was.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::restart::Lifeline;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tokencore::Vocab;
use letibot_tokencore::store::{IntentKind, Store};
use letibot_tools::NullToolSink;
use letibot_transcript::{Speaker, ToolCall, TranscriptItem, UserPart};
use letibot_turn::Endpoint;

mod support;

use support::canned::Frame;
use support::qwen::{THINK_CLOSE, a_plain_answer_turn, ids, spoken};
use support::stub::{read_request, write_frames, write_props};

/// Qwen's own ids, the same values the turn crate's canned tests pin (`message_between_turns.rs`).
const THINK_OPEN: u32 = 248068;
const TOOL_CALL_OPEN: u32 = 248058;
const TOOL_CALL_CLOSE: u32 = 248059;

const TO_THE_TASK: &str = "the task is done, waiting";
const TO_THE_PARENT: &str = "understood, reporting now";

const PATIENCE: Duration = support::wait::PATIENCE;

// ---------------------------------------------------------------------------
// The fixtures - `message_between_turns.rs`'s, which is the file this one sits beside
// ---------------------------------------------------------------------------

fn config(
    session_id: &str,
    root: &Path,
    endpoint: Endpoint,
    store: &Path,
    one_at_a_time: bool,
) -> Config {
    let mut cfg = Config::for_this_box(root);
    cfg.dialect = Dialect::Qwen;
    // The UNCONFINED seat with the delegation trio: `task`, `task_result`, `task_message`. With
    // `allow_bash` it seats `job_kill` too, which is how a queued child is withdrawn.
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    cfg.endpoint = endpoint;
    cfg.http_retries = 0;
    cfg.context_window = Some(32_768);
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.vocab_gguf = support::vocab::gguf();
    if one_at_a_time {
        // One running child per tree: the second spawn queues behind the first, which is the state
        // the first three tests stand in.
        cfg.leticode.subagents.max_running = Some(1);
    }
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
            letibot_transcript::ToolOutcome::Backgrounded { handle, .. } => handle,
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
            letibot_transcript::ToolOutcome::Ok => Ok(r.payload),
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

    fn hub(&self, id: &str) -> Arc<Hub> {
        self.registry.get(id).expect("the parent's hub")
    }
}

/// The tree is DRAINED at the end of a test - `message_between_turns.rs`'s crash fix: a child
/// thread still inside libllama when `exit()` finalizes it is a SIGSEGV after every test passed.
impl Drop for Parent {
    fn drop(&mut self) {
        self.gate.release(usize::MAX);
        self.registry.close();
        if !self.harness.wait_for_children(PATIENCE) && !std::thread::panicking() {
            panic!("the tree still had a subagent thread after {PATIENCE:?} of waiting");
        }
    }
}

// --- the child's own log and the store -----------------------------------------------------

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

fn warnings(hub: &Hub) -> Vec<(String, String)> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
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

/// Every user row in a session's STORE, as (speaker, text): what a resume replays and what the
/// marks were written against.
fn stored_user_rows(path: &Path, session: &str) -> Vec<(Speaker, String)> {
    let store = Store::open(path).expect("the store opens");
    let Some(transcript) = store
        .current_transcript_id(session)
        .expect("the transcript id")
    else {
        return Vec::new();
    };
    store
        .load_transcript(&transcript)
        .expect("the transcript loads")
        .items
        .iter()
        .filter_map(|(item, _, _)| match item {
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
        })
        .collect()
}

/// The message intents the store holds for `session`: how many are open, and how many delivered -
/// closed by delivery, not by a drop.
fn intents(path: &Path, session: &str) -> (usize, usize) {
    let store = Store::open(path).expect("the store opens");
    let open = store
        .open_intents(session, IntentKind::Message)
        .expect("the open intents")
        .len();
    let all = store
        .intents_of(session)
        .expect("the intents")
        .into_iter()
        .filter(|i| i.kind == "message")
        .collect::<Vec<_>>();
    let delivered = all.iter().filter(|i| i.delivered()).count();
    (open, delivered)
}

fn wait_for(hub: &Hub, what: impl Fn(&Hub) -> Option<String>) -> String {
    let began = Instant::now();
    while began.elapsed() < PATIENCE {
        if let Some(found) = what(hub) {
            return found;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "nothing the test waited for arrived within {PATIENCE:?} — the session's log:\n{:#?}",
        hub.retained().iter().map(|e| &e.event).collect::<Vec<_>>()
    );
}

fn wait_until(what: &str, f: impl FnMut() -> bool) {
    assert!(
        support::wait::wait_until(PATIENCE, f),
        "timed out waiting for {what}"
    );
}

// --- the stub --------------------------------------------------------------------------------

/// A model that answers on a gate and keeps every request it was asked (`message_between_turns.rs`).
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
    released: usize,
}

impl Stub {
    fn answering(scripts: Vec<Vec<Frame>>, requests: usize) -> Stub {
        let stub = Stub::held(scripts, requests);
        stub.release(requests);
        stub
    }

    fn held(scripts: Vec<Vec<Frame>>, requests: usize) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let addr = listener.local_addr().unwrap();
        let shared = Arc::new(Gate {
            inner: Mutex::new(Inner::default()),
            cv: Condvar::new(),
        });
        let mine = shared.clone();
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
                    while g.released <= i {
                        g = mine.cv.wait(g).unwrap();
                    }
                }
                let _ = write_frames(stream, &scripts[i % scripts.len()]);
                i += 1;
            }
        });
        Stub {
            endpoint: Endpoint::new(addr.ip().to_string(), addr.port()),
            shared,
            handle: Some(handle),
        }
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

    fn release(&self, n: usize) {
        let mut g = self.shared.inner.lock().unwrap();
        g.released = g.released.max(n);
        self.shared.cv.notify_all();
    }

    /// What the model was handed for request `n`, detokenized.
    fn prompt_of(&self, n: usize, vocab: &Vocab) -> String {
        let body = self.shared.inner.lock().unwrap().bodies[n].clone();
        let json: serde_json::Value =
            serde_json::from_str(&body).unwrap_or_else(|e| panic!("request {n} is JSON: {e}"));
        let ids: Vec<u32> = json["prompt"]
            .as_array()
            .unwrap_or_else(|| panic!("request {n} carries a prompt: {body}"))
            .iter()
            .map(|v| v.as_u64().expect("a token id") as u32)
            .collect();
        vocab
            .detokenize(&ids, true)
            .unwrap_or_else(|e| panic!("request {n}'s ids decode: {e}"))
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.release(usize::MAX);
        if let Some(h) = self.handle.take() {
            drop(h);
        }
    }
}

/// A turn that calls ONE tool and ends - so the turn has a round boundary, the only place a turn
/// in flight can be told anything (`message_between_turns.rs`'s shape, byte for byte).
fn a_tool_call_turn(vocab: &Vocab, call: &str, n_prompt: u64) -> Vec<Frame> {
    let call_ids = ids(vocab, call);
    let mut frames = vec![Frame::Progress {
        total: n_prompt,
        processed: n_prompt,
    }];
    frames.push(Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    frames.push(Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    frames.push(Frame::Token {
        id: TOOL_CALL_OPEN,
        text: "<tool_call>",
    });
    frames.extend(spoken(vocab, &call_ids));
    frames.push(Frame::Token {
        id: TOOL_CALL_CLOSE,
        text: "</tool_call>",
    });
    frames.push(Frame::Final {
        stop_type: "eos",
        n_decoded: (call_ids.len() + 4) as u64,
        n_prompt,
        cache_n: 0,
    });
    frames
}

fn read_call(path: &str) -> String {
    format!("\n<function=read>\n<parameter=path>\n{path}\n</parameter>\n</function>\n")
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self { path }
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

// ---------------------------------------------------------------------------
// THE ONES THIS CHANGE EXISTS FOR
// ---------------------------------------------------------------------------

/// A second child queued behind the running cap has no session to queue on. Two messages to it are
/// KEPT - written to the store, counted in the answer - and the child reads them as ONE row after
/// its brief when it starts, in order behind separators, both marked by the commit that stores it.
#[test]
fn two_messages_to_a_queued_child_arrive_as_one_delivery_after_its_brief() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-intents-queued");
    let path = dir.path().join("sessions.db");
    let parent_id = "s-parent-who-waits";

    const FIRST: &str = "first: the parser half is the one to finish";
    const SECOND: &str = "second: and leave the emitter for later";

    let parts = parts_for(&config(
        parent_id,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        true,
    ));
    let answer = |thinking: &str| a_plain_answer_turn(&parts.vocab, thinking, TO_THE_TASK, 30);
    // Request 0 is the running child's turn, held so the cap stays full; request 1 is the queued
    // child's first turn once the place frees.
    let stub = Arc::new(Stub::held(vec![answer("holding"), answer("starting")], 2));

    let cfg = config(parent_id, dir.path(), stub.endpoint.clone(), &path, true);
    let parent = a_parent(parent_id, &parts, &cfg, stub.clone());
    let running = parent.spawn("hold the only place there is");
    assert!(
        stub.wait_for_requests(1),
        "the first child never sent its first round"
    );

    // The second child queues behind the cap - the state this test is about.
    let queued = parent.spawn("wait for a place, then do the other half");
    wait_until("the second child to be queued", || {
        parent.task_result(&queued).payload.contains("queued")
    });

    // Both KEPT: nothing is refused, and the answer counts what waits.
    let said = parent
        .message(&queued, FIRST)
        .expect("a message to a queued child is kept, not refused");
    assert!(
        said.contains("KEPT") && said.contains("queued for a `[subagents]` place"),
        "the answer must say the message is kept and why nothing was queued: {said}"
    );
    assert!(
        said.contains("1 message(s) of yours are waiting"),
        "and count what waits: {said}"
    );
    let said = parent
        .message(&queued, SECOND)
        .expect("the second is kept too");
    assert!(
        said.contains("2 message(s) of yours are waiting"),
        "and counts both: {said}"
    );
    // Durable from the moment they were said: two open intents, nothing delivered.
    assert_eq!(intents(&path, &queued), (2, 0));
    assert_eq!(
        intents(&path, &running),
        (0, 0),
        "the running child was not sent anything"
    );

    // The place frees, and the queued child starts: its first request carries the brief, then the
    // one row - the first message, the separator, the second - in that order.
    stub.release(usize::MAX);
    assert!(
        stub.wait_for_requests(2),
        "the queued child never started once the place freed"
    );
    let first_prompt = stub.prompt_of(1, &parts.vocab);
    let brief = first_prompt
        .find("wait for a place, then do the other half")
        .expect("the brief is in the first prompt");
    let at_first = first_prompt.find(FIRST).expect("the first message");
    let at_separator = first_prompt
        .find("--- message 2 of 2, ")
        .expect("the separator names the second of two");
    let at_second = first_prompt.find(SECOND).expect("the second message");
    assert!(
        brief < at_first && at_first < at_separator && at_separator < at_second,
        "the brief, then the messages in order, each behind its separator:\n{first_prompt}"
    );
    assert!(
        first_prompt[at_separator..].contains(", from the parent ---"),
        "the separator names the sender: {}",
        &first_prompt[at_separator..at_separator + 60]
    );

    // ONE row in the child's transcript, after the brief, and both intents marked by its commit.
    wait_until("the queued child to answer", || {
        parent.task_result(&queued).outcome == letibot_transcript::ToolOutcome::Ok
    });
    let queued_hub = parent.hub_of(&queued);
    let rows = user_rows(&queued_hub);
    let with_first: Vec<&(Speaker, String)> = rows
        .iter()
        .filter(|(s, t)| *s == Speaker::Agent && t.contains(FIRST))
        .collect();
    assert_eq!(
        with_first.len(),
        1,
        "the two messages are ONE row, not two: {rows:#?}"
    );
    assert!(
        with_first[0].1.contains(SECOND) && with_first[0].1.contains("--- message 1 of 2, "),
        "and the row holds both, the first behind its own separator: {}",
        with_first[0].1
    );
    let brief_at = rows
        .iter()
        .position(|(_, t)| t.contains("wait for a place, then do the other half"))
        .expect("the brief row");
    let delivery_at = rows
        .iter()
        .position(|(_, t)| t.contains(FIRST))
        .expect("the delivery row");
    assert!(
        brief_at < delivery_at,
        "the delivery follows the brief: {rows:#?}"
    );
    // The store agrees: both marked delivered by the commit that stored the row, nothing open.
    assert_eq!(intents(&path, &queued), (0, 2));
    let stored = stored_user_rows(&path, &queued);
    assert_eq!(
        stored
            .iter()
            .filter(|(s, t)| *s == Speaker::Agent && t.contains(FIRST))
            .count(),
        1,
        "and the child's STORE holds the delivery once: {stored:#?}"
    );
    // The running child's turn ends as it would have, told nothing.
    wait_until("the running child to answer", || {
        parent.task_result(&running).outcome == letibot_transcript::ToolOutcome::Ok
    });
}

/// A queued child withdrawn before it starts takes its messages with it: the intents are closed
/// with the reason, the kill's own answer carries the count, and the sender is told on its hub.
#[test]
fn a_withdrawn_queued_childs_messages_are_dropped_and_the_sender_told_with_the_count() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-intents-withdrawn");
    let path = dir.path().join("sessions.db");
    let parent_id = "s-parent-who-withdraws";

    let parts = parts_for(&config(
        parent_id,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        true,
    ));
    let answer = a_plain_answer_turn(&parts.vocab, "working", TO_THE_TASK, 30);
    let stub = Arc::new(Stub::held(vec![answer], 1));

    let cfg = config(parent_id, dir.path(), stub.endpoint.clone(), &path, true);
    let parent = a_parent(parent_id, &parts, &cfg, stub.clone());
    let _running = parent.spawn("hold the only place there is");
    let queued = parent.spawn("wait for a place, then do the other half");
    wait_until("the second child to be queued", || {
        parent.task_result(&queued).payload.contains("queued")
    });
    parent
        .message(&queued, "first: do not start without me")
        .expect("kept");
    parent
        .message(&queued, "second: in fact do not start at all")
        .expect("kept");
    assert_eq!(intents(&path, &queued), (2, 0));

    // Withdrawn: the parent's own stop takes its children with it - the queued one out of the
    // queue - and its messages go with it. (`job_kill` is the same runner door; its card needs a
    // person, which this fixture has none of.)
    let stopped = parent
        .harness
        .stop_children(letibot_tools::builtins::task::StopBy::Parent);
    assert!(
        stopped.as_deref().is_some_and(|s| s.contains(&queued)),
        "the stop names the child it took: {stopped:?}"
    );
    // Nothing is open any more, and nothing was delivered: closed with the reason, not marked.
    assert_eq!(intents(&path, &queued), (0, 0));
    let store = Store::open(&path).unwrap();
    let closed = store.intents_of(&queued).unwrap();
    assert_eq!(closed.len(), 2, "{closed:#?}");
    assert!(
        closed
            .iter()
            .all(|i| i.note == "dropped: the child was stopped before it started"),
        "{closed:#?}"
    );
    // And the sender is told on its own hub, with the count.
    wait_until("the parent's hub to be told", || {
        warnings(&parent.hub(parent_id))
            .iter()
            .any(|(code, detail)| code == "task_message_dropped" && detail.contains("2 message(s)"))
    });
}

/// A message to a child whose turn is running is unchanged: queued on its session, heard at its
/// next round boundary as the parent's words, once - and the intent behind it is marked by the
/// commit that stores that row, so a restart does not say it twice.
#[test]
fn a_running_childs_message_is_unchanged_and_its_intent_marked() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-intents-running");
    let path = dir.path().join("sessions.db");
    let parent_id = "s-parent-who-steers";

    const MESSAGE: &str = "stop and report what you have";

    std::fs::write(dir.path().join("note.txt"), "the plan, in one line\n")
        .expect("the file to read is written");
    // Relative to the session root, which is the scratch directory itself - so the path the child
    // spells and the path the file tools canonicalise it to are under the same root.
    let target = "note.txt".to_string();

    let parts = parts_for(&config(
        parent_id,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        false,
    ));
    let round0 = a_tool_call_turn(&parts.vocab, &read_call(&target), 30);
    let round1 = a_plain_answer_turn(&parts.vocab, "hearing", TO_THE_PARENT, 30);
    let stub = Arc::new(Stub::held(vec![round0, round1], 2));

    let cfg = config(parent_id, dir.path(), stub.endpoint.clone(), &path, false);
    let parent = a_parent(parent_id, &parts, &cfg, stub.clone());
    let handle = parent.spawn("read the note, then answer");
    let child = parent.hub_of(&handle);
    assert!(
        stub.wait_for_requests(1),
        "the child's first round was never sent"
    );

    let said = parent
        .message(&handle, MESSAGE)
        .expect("a message to a running child is accepted");
    assert!(
        said.contains("turn is running") && said.contains("round boundary"),
        "the answer is the running delivery's, as before: {said}"
    );
    // Kept behind it, open until the row is stored.
    assert_eq!(intents(&path, &handle), (1, 0));

    stub.release(1);
    assert!(
        stub.wait_for_requests(2),
        "the child never reached a second round — the message had no boundary to arrive at"
    );
    assert!(
        stub.prompt_of(1, &parts.vocab).contains(MESSAGE),
        "the message did not land in the running turn"
    );
    stub.release(2);
    wait_for(&child, |hub| {
        answers(hub)
            .iter()
            .any(|a| a.contains(TO_THE_PARENT))
            .then(|| "answered".to_string())
    });
    // Once, in the parent's own bytes; and the intent is spent.
    let rows = user_rows(&child);
    let heard: Vec<&(Speaker, String)> = rows
        .iter()
        .filter(|(s, t)| *s == Speaker::Agent && t.contains(MESSAGE))
        .collect();
    assert_eq!(heard.len(), 1, "heard once, in the turn: {heard:#?}");
    assert_eq!(
        heard[0].1,
        letibot_harnessd::harness::message_from_a_session(parent_id, MESSAGE, Some(parent_id)),
        "the row is `message_from_a_session`'s own bytes, not a paraphrase"
    );
    assert_eq!(intents(&path, &handle), (0, 1));
    assert!(
        warnings(&child).is_empty(),
        "no `message_idle` and no failed turn: {:#?}",
        warnings(&child)
    );
}

/// A child mid-turn is told something, and the daemon dies before the turn ends. The intent is
/// what survives: the resumed child reads the message ONCE, after its restart notice, the store
/// shows it delivered, and a second stop and reopen does not deliver it again.
#[test]
fn a_message_to_a_child_mid_turn_survives_the_daemons_death_once() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let Some(_) = support::room::room_for("three daemons and their children", 1024) else {
        return;
    };
    const PARENT: &str = "s-restart-parent-who-told";
    const MESSAGE: &str = "the emitter is cancelled; finish the parser and report";

    let dir = TempDir::new("harnessd-intents-restart");
    let path = dir.path().join("sessions.db");
    let parts = parts_for(&config(
        PARENT,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        false,
    ));
    let answer = || a_plain_answer_turn(&parts.vocab, "resuming", "finished the restored work", 30);

    // --- daemon one: a child mid-turn, told something ---
    let stub1 = Arc::new(Stub::held(vec![answer()], 1));
    let cfg1 = config(PARENT, dir.path(), stub1.endpoint.clone(), &path, false);
    let one = a_parent(PARENT, &parts, &cfg1, stub1.clone());
    let life = Lifeline::start(cfg1.store.clone(), one.registry.clone());
    let child = one.spawn("fix the flaky test");
    wait_until("the child's first turn to reach the model", || {
        stub1.wait_for_requests(1)
    });
    let said = one
        .message(&child, MESSAGE)
        .expect("a message to a running child is accepted");
    assert!(said.contains("turn is running"), "{said}");
    // Kept behind the live message, open: the stub never answers, so the child never polls.
    assert_eq!(intents(&path, &child), (1, 0));

    // The daemon's orderly stop is the death a fixture can give it: the turn is interrupted, and
    // the stop either carries what the turn never read into the transcript itself (one row stored,
    // the intent marked) or loses it with the hub (the intent still open) - exactly one of the two.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stub1.release(usize::MAX);
    });
    stop(one, Some(&life));
    let (open, delivered) = intents(&path, &child);
    assert_eq!(
        open + delivered,
        1,
        "one message, either still owed or delivered by the stop: open {open}, delivered {delivered}"
    );
    let stored_before = stored_user_rows(&path, &child);
    assert_eq!(
        stored_before
            .iter()
            .filter(|(s, t)| *s == Speaker::Agent && t.contains(MESSAGE))
            .count(),
        delivered,
        "a delivered intent has its row, and only then"
    );

    // --- daemon two: the child is resumed, and reads the message once, after the notice ---
    let stub2 = Arc::new(Stub::held(vec![answer()], 1));
    let cfg2 = config(PARENT, dir.path(), stub2.endpoint.clone(), &path, false);
    let mut two = a_parent(PARENT, &parts, &cfg2, stub2.clone());
    let notice = two
        .harness
        .restore_after_restart()
        .expect("the parent had a child to bring back");
    assert!(
        notice.contains(&child) && notice.contains("resumed"),
        "the child is brought back: {notice}"
    );
    let child_hub = two.hub_of(&child);
    wait_until("the resumed child's turn to reach the model", || {
        stub2.wait_for_requests(1)
    });
    // The model was handed the message exactly once, in the parent's own words - carried by the
    // stop, or kept for this turn and written after its notice.
    let prompt = stub2.prompt_of(0, &parts.vocab);
    assert_eq!(
        prompt.matches(MESSAGE).count(),
        1,
        "once in the resumed child's first prompt, however it arrived:\n{prompt}"
    );
    wait_until("the message row to be stored", || {
        intents(&path, &child) == (0, 1)
    });
    wait_until("the message row on the child's own hub", || {
        user_rows(&child_hub)
            .iter()
            .any(|(s, t)| *s == Speaker::Agent && t.contains(MESSAGE))
    });
    let stored = stored_user_rows(&path, &child);
    let with_message: Vec<&(Speaker, String)> = stored
        .iter()
        .filter(|(s, t)| *s == Speaker::Agent && t.contains(MESSAGE))
        .collect();
    assert_eq!(
        with_message.len(),
        1,
        "delivered ONCE, in the parent's own words: {stored:#?}"
    );
    assert_eq!(
        with_message[0].1,
        letibot_harnessd::harness::message_from_a_session(PARENT, MESSAGE, Some(PARENT)),
        "the kept message reads as a live one does"
    );

    // --- a second stop and reopen: the child is resumed again, and nothing is said twice ---
    let life2 = Lifeline::start(cfg2.store.clone(), two.registry.clone());
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stub2.release(usize::MAX);
    });
    stop(two, Some(&life2));
    let stub3 = Arc::new(Stub::answering(vec![answer()], 1));
    let cfg3 = config(PARENT, dir.path(), stub3.endpoint.clone(), &path, false);
    let mut three = a_parent(PARENT, &parts, &cfg3, stub3);
    three
        .harness
        .restore_after_restart()
        .expect("the child is still running and comes back");
    let child_hub = three.hub_of(&child);
    wait_until("the resumed child to answer", || {
        three.task_result(&child).outcome == letibot_transcript::ToolOutcome::Ok
    });
    let stored = stored_user_rows(&path, &child);
    assert_eq!(
        stored
            .iter()
            .filter(|(s, t)| *s == Speaker::Agent && t.contains(MESSAGE))
            .count(),
        1,
        "a second reopen does not deliver it again: {stored:#?}"
    );
    assert_eq!(intents(&path, &child), (0, 1));
    wait_until("the child's answer on its own hub", || {
        answers(&child_hub)
            .iter()
            .any(|a| a.contains("finished the restored work"))
    });
    let said_twice = user_rows(&child_hub)
        .iter()
        .filter(|(s, t)| *s == Speaker::Agent && t.contains(MESSAGE))
        .count();
    assert_eq!(said_twice, 1, "and once on its own hub too");
    stop(three, None);
}

/// The restart path itself: a child QUEUED when its daemon stops keeps its messages - the orderly
/// stop drops nothing, because the next daemon brings the child back - and the resumed child reads
/// them as one row after the brief it is finally asked, both marked by that row's commit.
#[test]
fn a_queued_childs_kept_messages_survive_the_restart_and_are_read_once() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let Some(_) = support::room::room_for("two daemons and their children", 1024) else {
        return;
    };
    const PARENT: &str = "s-restart-parent-who-queued";
    const FIRST: &str = "first: the brief still stands, start with the parser";
    const SECOND: &str = "second: and the emitter is cancelled";

    let dir = TempDir::new("harnessd-intents-queued-restart");
    let path = dir.path().join("sessions.db");
    let parts = parts_for(&config(
        PARENT,
        dir.path(),
        Endpoint::new("127.0.0.1", 1),
        &path,
        true,
    ));
    let answer = |thinking: &str| a_plain_answer_turn(&parts.vocab, thinking, TO_THE_TASK, 30);

    // --- daemon one: one child holds the place, a second queues behind it, and is told twice ---
    let stub1 = Arc::new(Stub::held(vec![answer("holding")], 1));
    let cfg1 = config(PARENT, dir.path(), stub1.endpoint.clone(), &path, true);
    let one = a_parent(PARENT, &parts, &cfg1, stub1.clone());
    let life = Lifeline::start(cfg1.store.clone(), one.registry.clone());
    let _running = one.spawn("hold the only place there is");
    assert!(
        stub1.wait_for_requests(1),
        "the running child never sent its round"
    );
    let queued = one.spawn("wait for a place, then do the other half");
    wait_until("the second child to be queued", || {
        one.task_result(&queued).payload.contains("queued")
    });
    one.message(&queued, FIRST).expect("kept");
    one.message(&queued, SECOND).expect("kept");
    assert_eq!(intents(&path, &queued), (2, 0));

    // The orderly stop: the running child's turn is interrupted, the queued one is left to be
    // brought back, and its messages are NOT dropped with it - the daemon is stopping, not the child.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        stub1.release(usize::MAX);
    });
    stop(one, Some(&life));
    assert_eq!(
        intents(&path, &queued),
        (2, 0),
        "kept across the stop: nothing delivered, nothing dropped"
    );

    // --- daemon two: the queued child is resumed - asked its brief at last, with the messages ---
    let stub2 = Arc::new(Stub::answering(vec![answer("starting")], 2));
    let cfg2 = config(PARENT, dir.path(), stub2.endpoint.clone(), &path, true);
    let mut two = a_parent(PARENT, &parts, &cfg2, stub2.clone());
    let notice = two
        .harness
        .restore_after_restart()
        .expect("the parent had children to bring back");
    assert!(
        notice.contains(&queued) && notice.contains("resumed"),
        "the queued child is brought back with the running one: {notice}"
    );
    wait_until("both children to ask the model under daemon two", || {
        stub2.wait_for_requests(2)
    });
    wait_until("the queued child to answer", || {
        two.task_result(&queued).outcome == letibot_transcript::ToolOutcome::Ok
            && two.task_result(&queued).payload.contains(TO_THE_TASK)
    });
    // Its first prompt: the brief, then ONE row with both messages in order behind separators.
    let prompts = (0..2)
        .map(|n| stub2.prompt_of(n, &parts.vocab))
        .collect::<Vec<_>>();
    let mine = prompts
        .iter()
        .find(|p| p.contains("wait for a place, then do the other half"))
        .expect("the queued child's first prompt");
    let brief = mine
        .find("wait for a place, then do the other half")
        .expect("the brief");
    let at_first = mine.find(FIRST).expect("the first message");
    let at_separator = mine.find("--- message 2 of 2, ").expect("the separator");
    let at_second = mine.find(SECOND).expect("the second message");
    assert!(
        brief < at_first && at_first < at_separator && at_separator < at_second,
        "the brief, then the messages in order:\n{mine}"
    );
    assert_eq!(mine.matches(FIRST).count(), 1, "and said once:\n{mine}");
    // The store: one row, both intents marked by its commit, nothing open.
    let stored = stored_user_rows(&path, &queued);
    let with_first = stored
        .iter()
        .filter(|(s, t)| *s == Speaker::Agent && t.contains(FIRST))
        .count();
    assert_eq!(with_first, 1, "ONE row in the store: {stored:#?}");
    assert_eq!(intents(&path, &queued), (0, 2));
    stop(two, None);
}

/// The daemon's orderly stop, in `cli.rs`'s order (`restart_restore.rs`'s).
fn stop(d: Parent, lifeline: Option<&Lifeline>) {
    d.registry.close();
    let _ = d
        .harness
        .stop_children(letibot_tools::builtins::task::StopBy::DaemonStop);
    assert!(
        d.harness.wait_for_children(PATIENCE),
        "a child thread outlived its daemon's stop"
    );
    if let Some(l) = lifeline {
        l.stopped();
    }
}
