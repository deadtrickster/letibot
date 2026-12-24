//! The three moments a parent's `task_model` names, measured on a CHILD that is RUNNING: which
//! door each of the child's rounds actually reached, and that the switch did not end its turn.
//!
//! The property is the landing, not the queueing. A line that reaches the child's queue is what
//! the base already did; what these pin is that the child's own turn takes it at the moment named:
//!
//! - `next-round` moves the NEXT round and finishes the one in flight;
//! - `turn-end` finishes EVERY round of the turn on the model it started on;
//! - `now` drops the call in flight and re-asks that same round on the new model;
//! - and a `turn-end` that lands while the round is STALLED is still waited out: the stalled round's
//!   pickup (R421) cuts for a line with no moment word, so the default moment has to be spelled.
//!
//! and that in all of them the child answers, with no `turn_failed`.
//!
//! The evidence is which loopback door received which of the child's requests, and the `model`
//! field of the body it received: the child starts on `deepseek` (door A) and is told `glm`, whose
//! door B it then reaches. Each door answers its parent and child roles from separate scripts, so
//! the parent's own rounds never move the child's script position.

mod support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tokencore::store::{SessionRecord, Store};
use letibot_transcript::{ToolOutcome, TranscriptItem};

/// How long the driver waits for something a correct build produces in milliseconds.
use support::wait::PATIENCE;

/// The parent's prompt. Its marker keeps the parent's own rounds out of the child's script.
const PROMPT: &str = "start the child and carry on";

/// The brief the parent's model hands the child. Only the child is handed it, so a request that
/// carries it and not [`PROMPT`] is the child's.
const CHILD_MARKER: &str = "marker: this child is the one";

/// The file a tool round reads, so the child's turn has a real second round.
const TOOL_FILE: &str = "notes.txt";

/// What each door answers, so the child's row says which door produced it as well as which door
/// the request reached.
const ON_A: &str = "the answer came from the door the child started on";
const ON_B: &str = "the answer came from the door the child was moved to";

/// The model the child starts on and the one it is told. `HERE` is door A, `THERE` is door B.
const HERE: &str = "deepseek";
const HERE_MODEL: &str = "deepseek-chat";
const THERE: &str = "glm/glm-4.6";
const THERE_MODEL: &str = "glm-4.6";

/// How many slow ticks a streaming round dribbles, and the gap: the window the parent's tell lands
/// in. The engine polls its steering once per delta, so a tell typed during the ticks is taken at
/// the boundary the moment names.
const TICKS: usize = 40;
const TICK_MS: u64 = 150;

/// How long a SILENT round holds the connection with no byte at all: past the fixture's
/// `slow_notice_seconds`, so the silence watch reads the round as stalled, and well inside the
/// door's own first-byte deadline, so the round still answers.
const SILENT_MS: u64 = 4_000;

// ---------------------------------------------------------------------------
// The two doors
// ---------------------------------------------------------------------------

/// What a door does with one request of one role. The last act repeats, so a turn that asks more
/// rounds than scripted keeps answering rather than hanging the test.
#[derive(Clone, Copy)]
enum Act {
    /// [`TICKS`] slow text ticks, then a `read` tool call: a round that stays in flight and forces
    /// another round.
    TicksThenTool,
    /// [`TICKS`] slow text ticks, then a `task` call: the parent's first round, which starts the
    /// child this file moves and dribbles long enough for the tell to land inside it.
    TicksThenTask,
    /// No byte for [`SILENT_MS`], then the same `read` tool call: the round a silence watch reads as
    /// STALLED, which is the one reading the R421 pickup acts on.
    SilentThenTool,
    /// One text answer, all at once.
    Answer(&'static str),
}

/// One loopback model, with a script for the parent's rounds and one for the child's. Every round
/// it answers is recorded with the `model` field the body carried.
#[derive(Clone)]
struct Door {
    port: u16,
    /// `(is_child, model)` per round, in arrival order. A body-less request is the usage poll and
    /// is neither a round nor recorded.
    rounds: Arc<Mutex<Vec<(bool, String)>>>,
}

impl Door {
    fn new(parent: &'static [Act], child: &'static [Act]) -> Door {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let rounds: Arc<Mutex<Vec<(bool, String)>>> = Default::default();
        let seen = rounds.clone();
        // One thread per connection: a held or slow round for the child must not sit on the socket
        // the parent's next round needs.
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let body = read_request(&mut s);
                // The usage poll's GET has no body: it is not a round and spends no script slot.
                if body.is_empty() {
                    let _ = write!(
                        s,
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = s.flush();
                    continue;
                }
                let is_child = body.contains(CHILD_MARKER) && !body.contains(PROMPT);
                let asked_model = body_model(&body);
                let (n, at) = {
                    let mut log = seen.lock().unwrap_or_else(|e| e.into_inner());
                    log.push((is_child, asked_model));
                    // The position is this ROLE's own: the parent's rounds never move the child's.
                    (
                        log.iter().filter(|(c, _)| *c == is_child).count(),
                        if is_child { child } else { parent },
                    )
                };
                let act = at[(n - 1).min(at.len() - 1)];
                let ticks = matches!(act, Act::TicksThenTool | Act::TicksThenTask);
                // The stalled round's silence goes BEFORE the first byte - that is the only reading
                // the watch takes - and the round then answers like any other.
                if matches!(act, Act::SilentThenTool) {
                    std::thread::sleep(Duration::from_millis(SILENT_MS));
                }
                let payload = match act {
                    Act::TicksThenTool | Act::TicksThenTask | Act::SilentThenTool => {
                        let mut p = String::new();
                        if ticks {
                            for i in 0..TICKS {
                                p.push_str(&format!(
                                    "data: {{\"choices\":[{{\"delta\":{{\"content\":\" tick {n}-{i}\"}}}}]}}\n\n"
                                ));
                            }
                        }
                        // The parent's round starts a CHILD; a child's round reads a file, which is
                        // what forces the second round the moment has to land between.
                        let (name, args) = match act {
                            Act::TicksThenTask => {
                                ("task", format!("{{\\\"prompt\\\":\\\"{CHILD_MARKER}\\\"}}"))
                            }
                            _ => ("read", format!("{{\\\"path\\\":\\\"{TOOL_FILE}\\\"}}")),
                        };
                        p.push_str(&format!(
                            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_{n}\",\
                             \"function\":{{\"name\":\"{name}\",\"arguments\":\"{args}\"}}}}]}}}}]}}\n\n\
                             data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
                             data: [DONE]\n\n"
                        ));
                        p
                    }
                    Act::Answer(text) => format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
                         data: [DONE]\n\n"
                    ),
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    payload.len()
                );
                let _ = s.flush();
                if ticks {
                    // Announced whole, then dribbled: this is what keeps a round in flight across a
                    // tell, and what a cancel closes mid-stream.
                    for line in payload.split_inclusive("\n\n") {
                        if write!(s, "{line}").is_err() || s.flush().is_err() {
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
        Door { port, rounds }
    }

    /// The child's rounds this door answered, with the `model` each body carried.
    fn child_rounds(&self) -> Vec<String> {
        self.rounds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(is_child, _)| *is_child)
            .map(|(_, model)| model.clone())
            .collect()
    }

    fn child_count(&self) -> usize {
        self.child_rounds().len()
    }
}

/// The `model` field of one chat-completions body: which model the round was ASKED on.
fn body_model(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["model"].as_str().map(String::from))
        .unwrap_or_default()
}

/// Drain one request - headers plus the body its `Content-Length` names.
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

// ---------------------------------------------------------------------------
// The parent, its child, and the two doors under them
// ---------------------------------------------------------------------------

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "task-model-moments-{tag}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
            {
                static N: AtomicUsize = AtomicUsize::new(0);
                N.fetch_add(1, Ordering::Relaxed)
            }
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the temp dir");
        std::fs::write(path.join(TOOL_FILE), "the file a tool round reads\n").expect("the file");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A parent, a child, and the two doors: the child starts on `deepseek` (door A) and every tell in
/// this file names `glm`, whose door is B. Nothing here is the operator's config: the providers
/// file, the store and the workspace are all this test's own.
struct Tree {
    _dir: TempDir,
    registry: Arc<Registry>,
    parent: Harness,
    a: Door,
    b: Door,
    child: String,
}

impl Tree {
    fn open(tag: &str, child_on_a: &'static [Act]) -> Tree {
        Tree::open_with(tag, child_on_a, None)
    }

    /// `open`, with one knob: `slow_notice_seconds` for the door the child starts on. The stalled
    /// round's pickup rides on that reading, and the built-in fifteen would make the test wait a
    /// quarter of a minute for what a second gives.
    fn open_with(tag: &str, child_on_a: &'static [Act], slow_notice: Option<u64>) -> Tree {
        let dir = TempDir::new(tag);
        let a = Door::new(
            &[Act::TicksThenTask, Act::Answer("the parent carried on")],
            child_on_a,
        );
        let b = Door::new(
            &[Act::Answer("the parent on the new door")],
            &[Act::Answer(ON_B)],
        );
        let providers = dir.path().join("providers.toml");
        std::fs::write(
            &providers,
            format!(
                "# Written by task_model_moments.rs. Nothing here is the operator's file.\n\
                 [{HERE}]\nkey = \"sk-test\"\n\
                 url = \"http://127.0.0.1:{}/v1/chat/completions\"\n\n\
                 [glm]\nkey = \"sk-test\"\n\
                 url = \"http://127.0.0.1:{}/v1/chat/completions\"\n",
                a.port, b.port
            ),
        )
        .expect("the providers file");

        let store = dir.path().join("sessions.db");
        let parent_id = "s-parent-of-moments";
        seed_session(&store, parent_id, dir.path());
        let mut cfg = Config::for_this_box(dir.path());
        cfg.dialect = Dialect::Qwen;
        // `leticode`: unconfined, and it seats `task`, `task_model` and `task_result`. `coder`
        // refuses to open on a Mac, which would make this file measure an absent boundary.
        cfg.seat = Seat::Leticode;
        // A cloud session's ledger counts BYTES, and a `leticode` prompt is a large one: at 32 768
        // the parent's own turn hit the context wall after its first round and no child was ever
        // started. The window is room for the prompt, not part of what is being proved.
        cfg.context_window = Some(131_072);
        cfg.store = Some(store.clone());
        cfg.session_id = parent_id.to_string();
        cfg.web_search = None;
        cfg.permission = Vec::new();
        cfg.http_retries = 0;
        cfg.endpoint_waits = Vec::new();
        cfg.limit_retry_rounds = 0;
        // The delivery log is the CHILD's, and it belongs in this test's dir: `for_this_box`
        // points it at the operator's logs, where a fixture would write over a real session's.
        cfg.logs_root = Some(dir.path().join("logs"));
        cfg.providers_file = Some(providers);
        cfg.provider = Some(ProviderConfig {
            name: HERE.into(),
            model: Some(HERE_MODEL.into()),
            api_key: None,
            thinking: false,
        });
        if let Some(secs) = slow_notice {
            // The deadline is read off `cfg.leticode` by `Config::deadlines_for`, and `for_this_box`
            // hands the default with no file - so this file adds the one number and nothing else.
            let deadlines = dir.path().join("letibot/leticode.toml");
            std::fs::create_dir_all(deadlines.parent().expect("the letibot dir"))
                .expect("the letibot dir");
            std::fs::write(
                &deadlines,
                format!("[provider.{HERE}]\nslow_notice_seconds = {secs}\n"),
            )
            .expect("the deadline file");
            cfg.leticode = letibot_harnessd::leticode_config::LeticodeConfig::load(&deadlines)
                .expect("the deadline file parses");
        }
        let parts = Parts::load(&cfg).expect("the vocabulary must load");
        // The operator's per-project mode is not this test's business.
        *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

        let registry = Registry::new();
        let hub = registry.new_hub(parent_id.to_string());
        registry
            .adopt(hub.clone(), parent_id.to_string(), wiring(&cfg), None)
            .expect("the parent is in the registry");
        let mut parent =
            Harness::open_with_registry(&parts, cfg.clone(), hub, None, None, registry.clone())
                .expect("the parent opens");
        // One real turn: its first round calls `task`, so the child is the real one the daemon's
        // runner started, on the parent's own model, answering on door A.
        parent
            .submit_operator(PROMPT)
            .expect("the turn that starts the child");
        let child = parent
            .items()
            .iter()
            .find_map(|i| match i {
                TranscriptItem::ToolResult {
                    name,
                    outcome: ToolOutcome::Backgrounded { handle, .. },
                    ..
                } if name == "task" => Some(handle.clone()),
                _ => None,
            })
            .expect("the `task` call's result row names the child it started");
        Tree {
            _dir: dir,
            registry,
            parent,
            a,
            b,
            child,
        }
    }

    fn child_hub(&self) -> Arc<letibot_sessionlog::hub::Hub> {
        self.registry.get(&self.child).expect("the child's hub")
    }

    /// The parent's own door, invoked as the tool a parent model calls: the real `task_model`, with
    /// the moment's word, through the runtime this session was seated with.
    fn tell(&self, when: Option<&str>) -> String {
        let rt = self.parent.runtime_handle();
        let mut args = serde_json::json!({"task": self.child, "model": THERE});
        if let Some(when) = when {
            args["when"] = serde_json::Value::String(when.to_string());
        }
        let call = letibot_transcript::ToolCall {
            id: "call_task_model".into(),
            name: "task_model".into(),
            arguments: args.to_string(),
        };
        let mut sink = letibot_tools::NullToolSink;
        rt.invoke("t1", &call, &mut sink).payload
    }

    /// What `task_result` says about the child RIGHT NOW - the row the parent reads, with its model
    /// clause and its pending clause.
    fn row(&self) -> String {
        let rt = self.parent.runtime_handle();
        let call = letibot_transcript::ToolCall {
            id: "call_task_result".into(),
            name: "task_result".into(),
            arguments: serde_json::json!({"task": self.child}).to_string(),
        };
        let mut sink = letibot_tools::NullToolSink;
        rt.invoke("t2", &call, &mut sink).payload
    }

    /// The child's assistant rows, in order: what its turns committed.
    fn child_texts(&self) -> Vec<String> {
        self.child_hub()
            .snapshot()
            .items
            .iter()
            .filter_map(|i| i.item.as_ref())
            .filter_map(|i| match i {
                TranscriptItem::Assistant { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// How many of the child's turns ended in `turn_failed`: the switch must not be one.
    fn child_failures(&self) -> usize {
        use letibot_sessionlog::event::SessionEvent;
        self.child_hub()
            .retained()
            .iter()
            .filter(|e| matches!(e.event, SessionEvent::TurnFailed { .. }))
            .count()
    }

    /// Wait until the child has ANSWERED with these words. A turn is not over between two of its
    /// own rounds - `turn_in_flight` is the ROUND's flag, false for the whole of a tool call - so a
    /// turn's end is proved by the row it committed, which is the claim each test makes anyway.
    fn the_child_has_answered(&self, what: &str) {
        self.until("the child's answer to be committed", |t| {
            t.child_texts().iter().any(|x| x.contains(what))
        });
    }

    /// Wait until a fact about the tree holds - the doors saw it.
    fn until(&self, what: &str, pred: impl Fn(&Tree) -> bool) {
        let began = Instant::now();
        while began.elapsed() < PATIENCE {
            if pred(self) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "{what} did not happen in {PATIENCE:?}: A {:?}, B {:?}",
            self.a.child_rounds(),
            self.b.child_rounds()
        );
    }

    /// Wait for the child's row to carry the clauses it must - the row is written by the door that
    /// takes the switch, which can be a moment after the turn's own ending.
    fn row_says(&self, what: &str, clauses: &[&str]) -> String {
        let began = Instant::now();
        loop {
            let row = self.row();
            if clauses.iter().all(|c| row.contains(c)) {
                return row;
            }
            if began.elapsed() >= PATIENCE {
                panic!("{what}: the row never said {clauses:?}; last read {row}");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Ask the child for one more turn - the door a parked child answers on.
    fn message(&self, text: &str) -> String {
        let rt = self.parent.runtime_handle();
        let call = letibot_transcript::ToolCall {
            id: "call_task_message".into(),
            name: "task_message".into(),
            arguments: serde_json::json!({"task": self.child, "text": text}).to_string(),
        };
        let mut sink = letibot_tools::NullToolSink;
        rt.invoke("t3", &call, &mut sink).payload
    }
}

fn wiring(cfg: &Config) -> SessionWiring {
    SessionWiring {
        model: cfg.model.clone(),
        dialect: "qwen".into(),
        endpoint: "http://127.0.0.1:1".into(),
        workspace: cfg.workspace.display().to_string(),
    }
}

fn seed_session(store: &std::path::Path, id: &str, workspace: &std::path::Path) {
    let s = Store::open(store).expect("seeding the store");
    s.put_session(&SessionRecord {
        id: id.to_string(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: workspace.display().to_string(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .expect("the session row");
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.registry.remove(&self.child);
        self.registry.remove("s-parent-of-moments");
        // The hubs close before the thread is waited for: a parked child's own thread waits on its
        // hub, so closing it is what lets the thread end. The THREAD is the last thing that holds
        // the vocabulary - an exit while it runs finalizes libllama underneath it, which dies of
        // SIGSEGV after every test has already passed.
        self.registry.close();
        if !self.parent.wait_for_children(PATIENCE) && !std::thread::panicking() {
            panic!(
                "the tree still had a subagent thread after {PATIENCE:?} of waiting, hubs closed"
            );
        }
    }
}

/// The window: wait until the child's first round has reached door A and is dribbling, so the
/// tell lands inside a round that is in flight rather than before it or after it.
fn the_child_is_in_flight(tree: &Tree) {
    tree.until("the child's first round to reach door A", |t| {
        t.a.child_count() >= 1
    });
    std::thread::sleep(Duration::from_millis(TICK_MS * 3));
}

/// The STALLED window: the child's round has reached door A, said nothing at all, and the silence
/// watch has published the reading the R421 pickup acts on. A tell that lands here is one the round
/// can cut for - the one moment a parent named can be lost on the wire.
fn the_child_is_stalled(tree: &Tree) {
    use letibot_sessionlog::event::SessionEvent;
    tree.until("the child's round to reach door A", |t| {
        t.a.child_count() >= 1
    });
    tree.until("the stall reading on the child's round", |t| {
        t.child_hub().retained().iter().any(
            |e| matches!(&e.event, SessionEvent::ProviderTrouble { kind, .. } if kind == "stall"),
        )
    });
}

/// `next-round`: the round in flight and its tool call finish on the model the child started on,
/// and the NEXT round is the new model's first request. The child's turn is not ended - it answers.
#[test]
fn a_child_told_next_round_answers_on_the_new_model_at_its_next_round() {
    let tree = Tree::open("next-round", &[Act::TicksThenTool, Act::Answer(ON_A)]);
    the_child_is_in_flight(&tree);

    let said = tree.tell(Some("next-round"));
    assert!(
        said.contains(THERE) && said.contains("next round"),
        "the answer names the model and the moment it took: {said}"
    );

    tree.the_child_has_answered(ON_B);

    assert_eq!(
        tree.a.child_rounds(),
        vec![HERE_MODEL.to_string()],
        "THE LANDING: the round in flight finished on the model it started on, and no round of \
         that turn went to the new door"
    );
    assert_eq!(
        tree.b.child_rounds(),
        vec![THERE_MODEL.to_string()],
        "THE LANDING: the child's NEXT round went out on the new model, once"
    );
    assert_eq!(
        tree.child_failures(),
        0,
        "the switch ended the child's turn rather than moving a round of it"
    );
    assert!(
        tree.child_texts().iter().any(|t| t.contains(ON_B)),
        "the child's answer came from the new door: {:?}",
        tree.child_texts()
    );
    let row = tree.row_says(
        "the child's row after a `next-round` switch",
        &[&format!("on {THERE}"), "(next-round)"],
    );
    assert!(
        !row.contains("switching to"),
        "the row still calls a landed switch pending: {row}"
    );
}

/// `turn-end`: EVERY round of the turn the child was in finishes on the model it started on, and
/// the new model's first request is a LATER turn of the child's.
#[test]
fn a_child_told_turn_end_finishes_every_round_on_the_model_it_started() {
    let tree = Tree::open("turn-end", &[Act::TicksThenTool, Act::Answer(ON_A)]);
    the_child_is_in_flight(&tree);

    let said = tree.tell(Some("turn-end"));
    assert!(
        said.contains(THERE) && said.contains("END of the turn it is in"),
        "the answer names the model and the moment it took: {said}"
    );

    tree.the_child_has_answered(ON_A);

    assert_eq!(
        tree.a.child_rounds(),
        vec![HERE_MODEL.to_string(), HERE_MODEL.to_string()],
        "THE LANDING: every round of the turn the tell landed in - the one in flight AND the one \
         its tool call forced - stayed on the model the child started on"
    );
    assert_eq!(
        tree.b.child_rounds(),
        Vec::<String>::new(),
        "a `turn-end` tell moved a round of the running turn to the new door"
    );
    assert_eq!(
        tree.child_failures(),
        0,
        "the switch ended the child's turn rather than waiting for it"
    );
    assert!(
        tree.child_texts().iter().any(|t| t.contains(ON_A)),
        "the turn's answer came from the door the child started on: {:?}",
        tree.child_texts()
    );
    // The row, once the switch has landed at the turn's end: the model the child answers on has
    // moved, and the clause names the moment it was taken at.
    let row = tree.row_says(
        "the child's row after a `turn-end` switch",
        &[&format!("on {THERE}"), "(turn-end)"],
    );
    assert!(
        !row.contains("switching to"),
        "the row still calls a landed switch pending: {row}"
    );

    // And the moved-to door is the NEXT turn's, which is what `turn-end` promises.
    tree.message("one more thing before you go");
    tree.until("the child's next turn to reach door B", |t| {
        t.b.child_count() >= 1
    });
    tree.the_child_has_answered(ON_B);
    assert_eq!(
        tree.b.child_rounds(),
        vec![THERE_MODEL.to_string()],
        "the child's next turn did not answer on the model the parent moved it to"
    );
    assert!(
        tree.child_texts().iter().any(|t| t.contains(ON_B)),
        "the second turn's answer did not come from the new door: {:?}",
        tree.child_texts()
    );
}

/// The DEFAULT moment on the one door that can cut a moment: a round STALLED on a server that says
/// nothing takes a `/models` line that names no moment as `now` would, because a round that never
/// answers waits for an attempt boundary that never comes (R421). A `task_model NAME` with `when`
/// left off MEANS the turn's end, so the line has to carry the word: the stalled round answers on
/// the model it started on, and the new model's first request is a later turn.
///
/// THE DEFECT at the base: the turn's end spelled nothing on the line, so the parent was answered
/// "at the END of the turn it is in" while the line the child read was the bare one that door cuts
/// for - the call in flight cancelled and the round re-asked on the new model, which is `now`.
///
/// Box note: the pickup asks `mid_turn_switch_ok_in(line, foreign, None)`, which reads the BOX
/// default fleet for the name. On a box that declares a `[model."glm"]` entry it declines the line
/// for its own reason, and this scenario is not reproducible there.
#[test]
fn a_parents_default_moment_is_not_cut_for_by_a_stalled_round() {
    let tree = Tree::open_with(
        "stalled-turn-end",
        &[Act::SilentThenTool, Act::Answer(ON_A)],
        Some(1),
    );
    the_child_is_stalled(&tree);

    let said = tree.tell(None);
    assert!(
        said.contains(THERE) && said.contains("END of the turn it is in"),
        "the default moment is the turn's end, and the answer says so: {said}"
    );

    // At the base this is where it goes red: the stalled round cut the bare line for, so the child
    // answers on door B and never commits these words on door A.
    tree.the_child_has_answered(ON_A);

    assert_eq!(
        tree.a.child_rounds(),
        vec![HERE_MODEL.to_string(), HERE_MODEL.to_string()],
        "THE LANDING: the stalled round answered on the model it started on, and so did the round \
         its tool call forced - the tell was not cut for"
    );
    assert_eq!(
        tree.b.child_rounds(),
        Vec::<String>::new(),
        "THE DEFECT: a stalled round read the parent's default moment as `now` and re-asked the \
         round on the new model"
    );
    assert_eq!(
        tree.child_failures(),
        0,
        "waiting the stalled round out ended the child's turn"
    );
    let row = tree.row_says(
        "the child's row after a default-moment tell on a stalled round",
        &[&format!("on {THERE}"), "(turn-end)"],
    );
    assert!(
        !row.contains("switching to"),
        "the row still calls a landed switch pending: {row}"
    );

    // And the door the parent moved the child to is the NEXT turn's, which is what it was told.
    tree.message("one more thing before you go");
    tree.until("the child's next turn to reach door B", |t| {
        t.b.child_count() >= 1
    });
    tree.the_child_has_answered(ON_B);
    assert_eq!(
        tree.b.child_rounds(),
        vec![THERE_MODEL.to_string()],
        "the child's next turn did not answer on the model the parent moved it to"
    );
}

/// `now`: the call in flight is cancelled, its half answer dropped, and that SAME round is asked
/// again on the new model. The turn is not failed and not ended - it answers there.
#[test]
fn a_child_told_now_drops_the_call_in_flight_and_restarts_on_it() {
    let tree = Tree::open("now", &[Act::TicksThenTool, Act::Answer(ON_A)]);
    the_child_is_in_flight(&tree);

    let said = tree.tell(Some("now"));
    assert!(
        said.contains(THERE) && said.contains("cancelled"),
        "the answer names the model and says the call in flight is cancelled: {said}"
    );

    tree.the_child_has_answered(ON_B);

    assert_eq!(
        tree.a.child_rounds(),
        vec![HERE_MODEL.to_string()],
        "THE LANDING: the cancelled round was not asked again on the model it started on"
    );
    assert_eq!(
        tree.b.child_rounds(),
        vec![THERE_MODEL.to_string()],
        "exactly one re-ask of that round went out on the new model"
    );
    assert_eq!(
        tree.child_failures(),
        0,
        "the cancel ended the child's turn instead of restarting the round"
    );
    assert!(
        tree.child_texts().iter().any(|t| t.contains(ON_B)),
        "the child answered on the new door: {:?}",
        tree.child_texts()
    );
    assert!(
        tree.child_texts().iter().all(|t| !t.contains("tick")),
        "a tick of the dropped half answer became a row: {:?}",
        tree.child_texts()
    );
    let row = tree.row_says(
        "the child's row after a `now` switch",
        &[&format!("on {THERE}"), "(now)"],
    );
    assert!(
        !row.contains("switching to"),
        "the row still calls a landed switch pending: {row}"
    );
}
