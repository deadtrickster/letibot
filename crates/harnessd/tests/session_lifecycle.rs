//! One owner per session, and one lifecycle with an explicit close.

use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::sessions::{Outcome, Sessions};
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::{CommandKind, Hub};
use letibot_sessionlog::protocol::Caps;
use letibot_sessionlog::registry::{Registry, SessionWiring, Work, WorkOrIdle};
use letibot_tokencore::store::Store;
use letibot_tools::NullToolSink;
use letibot_transcript::{Speaker, ToolCall, TranscriptItem, UserPart};
use letibot_turn::Endpoint;

mod support;

use support::canned::Frame;
// The descriptors a binary's parallel tests need - see `room`'s own note: the soft open-file
// limit on this box is small and fifty concurrent subagents want more than it.
use support::qwen::a_plain_answer_turn;
use support::room;
use support::stub::{read_request, write_frames, write_props};

use support::wait::PATIENCE;

// ---------------------------------------------------------------------------
// Fixtures - `message_between_turns.rs`'s shapes, kept to what this file needs
// ---------------------------------------------------------------------------

fn config(session_id: &str, endpoint: Endpoint, store: &Path) -> Config {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = Dialect::Qwen;
    // `leticode`, the unconfined seat with the delegation trio (`task`, `task_result`
    // `task_message`) - and not `coder`, which has the trio but is a CONFINED seat
    cfg.seat = Seat::Leticode;
    cfg.endpoint = endpoint;
    cfg.http_retries = 0;
    cfg.context_window = Some(32_768);
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.vocab_gguf = support::vocab::gguf();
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

/// A model that answers every request at once with the next script (cycling), and answers a spawn's
/// `GET /props` with a window without consuming a script.
struct Stub {
    endpoint: Endpoint,
    turns: Arc<std::sync::atomic::AtomicUsize>,
}

impl Stub {
    fn answering(scripts: Vec<Vec<Frame>>) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let addr = listener.local_addr().unwrap();
        let turns = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = turns.clone();
        std::thread::spawn(move || {
            let mut i = 0usize;
            while let Ok((stream, _)) = listener.accept() {
                let (line, _body) = read_request(stream.try_clone().expect("clone the socket"));
                if line.starts_with("GET ") {
                    let _ = write_props(stream);
                    continue;
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = write_frames(stream, &scripts[i % scripts.len()]);
                i += 1;
            }
        });
        Stub {
            endpoint: Endpoint::new(addr.ip().to_string(), addr.port()),
            turns,
        }
    }

    fn turns(&self) -> usize {
        self.turns.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The root's own runtime, invoking one tool as a model's call would.
fn call(
    sessions: &Sessions<'_>,
    root: &str,
    name: &str,
    args: serde_json::Value,
) -> letibot_tools::ToolResult {
    let call = ToolCall {
        id: format!("call_{name}"),
        name: name.to_string(),
        arguments: args.to_string(),
    };
    sessions
        .harness_of(root)
        .expect("the root is open")
        .runtime_handle()
        .invoke("t1", &call, &mut NullToolSink)
}

fn spawn(sessions: &Sessions<'_>, root: &str, prompt: &str) -> String {
    let r = call(
        sessions,
        root,
        "task",
        serde_json::json!({"prompt": prompt}),
    );
    match r.outcome {
        letibot_transcript::ToolOutcome::Backgrounded { handle, .. } => handle,
        other => panic!("`task` did not start a child: {other:?} — {}", r.payload),
    }
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    assert!(
        support::wait::wait_until(PATIENCE, &mut f),
        "waited {PATIENCE:?} for {what}"
    );
}

/// Every operator row on a session's log.
fn operator_rows(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TranscriptContent { item, .. }
            | SessionEvent::TranscriptAppended {
                item: Some(item), ..
            } => match &**item {
                TranscriptItem::User { speaker, parts } if *speaker == Speaker::Operator => Some(
                    parts
                        .iter()
                        .filter_map(|p| match p {
                            UserPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Threads in this process whose name starts with `prefix` - `memwatch`'s own census (the line the
/// daemon's watchdog prints), so the test counts what an operator would read.
fn threads_named(prefix: &str) -> usize {
    letibot_harnessd::memwatch::thread_names()
        .into_iter()
        .filter(|(name, _)| name.starts_with(prefix))
        .map(|(_, n)| n)
        .sum()
}

/// The process's resident set, in KiB - for the record the test prints, not for an assertion.
fn rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse().ok())
        })
        .unwrap_or(0)
}

/// The window a session asks the door for before its first turn, answered wide. `support::stub`
/// answers 32 768, and the byte vocabulary counts a token a byte, so a child measured against that
/// tries to fold its own prompt before it can be stopped.
fn write_wide_props(mut stream: std::net::TcpStream) -> std::io::Result<()> {
    use std::io::Write;
    const BODY: &str = "{\"default_generation_settings\":{\"n_ctx\":1048576}}";
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{BODY}",
        BODY.len()
    )?;
    stream.flush()
}

/// A model endpoint that answers the door's own `GET` and takes every round: the request is read and
/// nothing is written back, so a turn against it is in flight for as long as the test holds it. That
/// is the state the daemon's idle close found the planner-loop's children in. [`Self::release`] lets
/// the held rounds end, which is how the test gets the child's own thread out of the way afterwards.
struct HangingStub {
    endpoint: Endpoint,
    /// How many rounds have been taken and are now held open.
    held: Arc<std::sync::atomic::AtomicUsize>,
    /// Every connection taken, so a wait that fails says what reached the stub at all.
    seen: Arc<std::sync::atomic::AtomicUsize>,
    /// The sockets of the rounds still held, so `release` can answer them.
    waiting: Arc<std::sync::Mutex<Vec<std::net::TcpStream>>>,
}

impl HangingStub {
    fn new() -> HangingStub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let addr = listener.local_addr().expect("the stub's address");
        let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = held.clone();
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let looked = seen.clone();
        let waiting = Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = waiting.clone();
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                looked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (line, _) = read_request(stream.try_clone().expect("clone the socket"));
                eprintln!("[stub] {line}");
                if line.starts_with("GET ") {
                    let _ = write_wide_props(stream);
                    continue;
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Held: nothing written, the socket kept so the round can be answered later.
                kept.lock().unwrap_or_else(|e| e.into_inner()).push(stream);
            }
        });
        HangingStub {
            endpoint: Endpoint::new(addr.ip().to_string(), addr.port()),
            held,
            seen,
            waiting,
        }
    }

    /// Let every held round end the way a round ends when the door answers it: the child's turn
    /// winds down and its thread leaves. This changes nothing about the stop - the row was written
    /// by the close - it only stops the child from being a session the daemon still runs.
    fn release(&self) {
        let held: Vec<std::net::TcpStream> = self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for stream in held {
            let _ = write_frames(
                stream,
                &[Frame::Final {
                    stop_type: "eos",
                    n_decoded: 0,
                    n_prompt: 0,
                    cache_n: 0,
                }],
            );
        }
    }
}

/// The row's state word, or `""` when there is no row yet.
fn the_rows_state(store: &Store, handle: &str) -> String {
    store
        .subagent_run(handle)
        .ok()
        .flatten()
        .map(|r| r.state)
        .unwrap_or_default()
}

/// The row's state and its outcome words - what a wait that fails has to say to be readable.
fn the_rows_state_and_outcome(store: &Store, handle: &str) -> String {
    store
        .subagent_run(handle)
        .ok()
        .flatten()
        .map(|r| format!("{} | {:?}", r.state, r.outcome))
        .unwrap_or_else(|| "no row".to_string())
}

/// The incident, at the daemon's own door: a session closed as idle while its child was mid-round.
/// `Sessions::close` is what the idle reaper's `ReapAct::Close` reaches through the registry, so
/// this is the whole route - close, `stop_children`, the runner, the slot, the record, the row - and
/// the row then says the DAEMON closed it, which is what leaves it the parent's to bring back.
#[test]
fn a_child_a_daemons_idle_close_stopped_is_resumable() {
    // The child has to run a turn for the close to catch it mid-round, and a child with no
    // vocabulary has no model to run one on - the same gate this file's other child tests carry.
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    let stub = HangingStub::new();
    let dir = TempDir::new("harnessd-close-cause");
    let path = dir.path.join("sessions.db");
    let mut cfg = config(ROOT, stub.endpoint.clone(), &path);
    // Wide, because the door's own `/props` answer decides the child's window and a child that fits
    // no window folds before it can be stopped - see [`write_wide_props`].
    cfg.context_window = Some(1_000_000);
    let parts = parts_for(&cfg);
    let registry = Registry::new();
    registry.set_source(
        letibot_harnessd::sessions::StoreSessions::open(&cfg).expect("the store opens"),
    );
    registry
        .create(ROOT, "the root", wiring(&cfg))
        .expect("the root is created");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the daemon opens");
    let store = Store::open(&path).expect("a second reader of the same store");

    let handle = spawn(&sessions, ROOT, "hold the round open");
    let begun = Instant::now();
    while stub.held.load(std::sync::atomic::Ordering::SeqCst) < 1 {
        let row = the_rows_state_and_outcome(&store, &handle);
        // A child that ended before its round reached the door is not the state this test is about,
        // and saying so at once is worth more than waiting out the patience on a dead child.
        if row.starts_with("failed") || row.starts_with("done") || row.starts_with("killed") {
            panic!("the child ended before its round reached the stub: {row}");
        }
        if begun.elapsed() > PATIENCE {
            panic!(
                "the child's round never reached the stub: {} connection(s) seen, {} round(s) held, row {row}",
                stub.seen.load(std::sync::atomic::Ordering::SeqCst),
                stub.held.load(std::sync::atomic::Ordering::SeqCst)
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(
        the_rows_state(&store, &handle),
        "running",
        "the child is mid-round when the close comes"
    );
    wait_until("the child's turn is in flight on its own hub", || {
        registry
            .get(&handle)
            .is_some_and(|hub| hub.status().running)
    });

    sessions.close(ROOT, letibot_tools::builtins::task::StopBy::DaemonClose);

    let run = store
        .subagent_run(&handle)
        .expect("the row reads")
        .expect("a spawn writes its row at the start");
    assert_eq!(run.state, "killed", "the child is stopped with its session");
    assert_eq!(
        run.stopped_by.as_deref(),
        Some("daemon:close"),
        "the row says the DAEMON closed its session, not that somebody killed it"
    );

    // Let the held round end: an interrupt is only heard where a delta arrives, so the stub answers
    // the round it was holding. What lands is the settlement the slot's own cause decides - the same
    // two words the close wrote, because the cause rode the slot and not the door that wrote it.
    stub.release();
    wait_until("the child's round ended when the stub answered it", || {
        registry
            .get(&handle)
            .map(|hub| !hub.status().running)
            .unwrap_or(true)
    });
    // The child's own session goes the way a daemon's tree close takes it: the registry entry is
    // what makes a session "running in this daemon", and a running session is not resumable.
    sessions.close(&handle, letibot_tools::builtins::task::StopBy::DaemonClose);
    assert_eq!(
        store
            .subagent_run(&handle)
            .expect("the row reads")
            .expect("the row")
            .stopped_by
            .as_deref(),
        Some("daemon:close"),
        "the settlement after the close left the cause alone"
    );
    // The parent comes back the way a session comes back after a close: its hub is made again and
    // the worker opens it, which is the state a `task_resume` is asked from.
    registry
        .create(ROOT, "the root", wiring(&cfg))
        .expect("the parent's hub again");
    sessions.open(ROOT).expect("the parent reopens");
    let answer = call(
        &sessions,
        ROOT,
        "task_resume",
        serde_json::json!({"task": handle}),
    );
    // A resume is a spawn-shaped act: the door answers with the handle it put back to work, not a
    // plain ok. A refusal would be `Failed`, which is what the incident left the parent with.
    assert!(
        matches!(
            &answer.outcome,
            letibot_transcript::ToolOutcome::Backgrounded { handle: h, .. } if h == &handle
        ),
        "a child the daemon's own close stopped is the parent's to bring back: {:?} {}",
        answer.outcome,
        answer.payload
    );

    let run = store
        .subagent_run(&handle)
        .expect("the row reads")
        .expect("the row");
    assert_eq!(
        run.state, "running",
        "the resumed child's row is its own again"
    );
    assert_eq!(
        run.stopped_by, None,
        "the cause goes with the stop it explained"
    );
    assert_eq!(
        run.outcome, None,
        "no dead daemon's outcome rides into the new turn"
    );
    assert_eq!(run.resumes, 1, "the row says it was brought back once");
}

/// One test at a time in this binary: the thread census is the PROCESS's, and a sibling test
/// spawning children in parallel would be counted as this one's leak.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// The worker's own loop, for one slice of time - `Daemon::run`'s arms that matter here. Answers
/// the commands it took, by session, so a test can say which sessions the worker served.
fn drive_worker(
    sessions: &mut Sessions<'_>,
    registry: &Registry,
    for_: Duration,
) -> Vec<(String, Outcome)> {
    let mut took = Vec::new();
    let until = Instant::now() + for_;
    while Instant::now() < until {
        let at = Instant::now() + Duration::from_millis(20);
        let deadline = sessions.next_idle_at().map_or(at, |d| d.min(at));
        match registry.next_work_until(Some(deadline)) {
            WorkOrIdle::Idle => {
                sessions.sweep_abandoned_calls();
                sessions.deliver_due_nags();
                sessions.park_idle_children();
            }
            WorkOrIdle::Closed => break,
            WorkOrIdle::Work(Work::Open(id)) => {
                let _ = sessions.open(&id);
            }
            WorkOrIdle::Work(Work::Command(id, cmd)) => {
                let out = sessions.dispatch(&id, &cmd);
                took.push((id, out));
            }
            WorkOrIdle::Work(Work::Woken(id)) => {
                let out = sessions.wake(&id);
                took.push((id, out));
            }
            // A session something closed: the worker's half is letting the harness go. This driver
            // is about turns, and a close is the daemon's own teardown - served here so the fixture
            // drains the bell the way the daemon does.
            WorkOrIdle::Work(Work::Close(id, by)) => {
                let _ = sessions.close(&id, letibot_harnessd::stop_cause::into_stop_by(by));
            }
        }
    }
    took
}

// ---------------------------------------------------------------------------
// One owner per session
// ---------------------------------------------------------------------------

/// A prompt to an attached, live subagent is served by its own thread only - the worker
/// races it and never wins.
#[test]
fn a_prompt_to_a_live_subagent_is_served_by_its_own_thread_only() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    let dir = TempDir::new("harnessd-one-owner");
    let path = dir.path.join("sessions.db");
    let root = "s-root-one-owner";
    let parts = parts_for(&config(root, Endpoint::new("127.0.0.1", 1), &path));
    let answer = a_plain_answer_turn(&parts.vocab, "thinking", "answered", 30);
    let stub = Stub::answering(vec![answer]);
    let cfg = config(root, stub.endpoint.clone(), &path);
    let registry = Registry::new();
    registry
        .create(root, "the root", wiring(&cfg))
        .expect("the root is created");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the daemon opens");
    // The root's own `Work::Open` (already open, so a no-op), drained before the race.
    drive_worker(&mut sessions, &registry, Duration::from_millis(50));

    let handle = spawn(&sessions, root, "do the task, then wait");
    wait_until("the child to answer its task", || {
        registry.get(&handle).is_some()
            && call(
                &sessions,
                root,
                "task_result",
                serde_json::json!({"task": handle}),
            )
            .outcome
                == letibot_transcript::ToolOutcome::Ok
    });
    let child = registry.get(&handle).expect("the child is live");
    let head = child.attach("tui", "dead", Caps::default(), 0);
    for n in 0..5 {
        child.submit(
            &head.head_id,
            format!("c{n}"),
            0,
            CommandKind::Prompt {
                text: format!("question {n}"),
                attachments: Vec::new(),
                context: None,
                from: None,
                delivery: Default::default(),
            },
        );
    }

    let mut took = Vec::new();
    let began = Instant::now();
    while began.elapsed() < PATIENCE {
        took.extend(drive_worker(
            &mut sessions,
            &registry,
            Duration::from_millis(100),
        ));
        let asked = operator_rows(&child);
        if (0..5).all(|n| asked.iter().any(|r| r.contains(&format!("question {n}"))))
            && !child.turn_in_flight()
            && child.census().commands == 0
        {
            break;
        }
    }
    let theirs: Vec<_> = took
        .iter()
        .filter(|(id, _)| id == &handle)
        .map(|(_, o)| match o {
            Outcome::Replied(_) => "replied".to_string(),
            Outcome::Compacted(_) => "compacted".to_string(),
            Outcome::Failed(e) => format!("failed: {e}"),
            Outcome::Ignored => "ignored".to_string(),
            Outcome::HandedOn => "handed on".to_string(),
        })
        .collect();
    assert!(
        theirs.is_empty(),
        "the worker served the child's own commands — a second writer: {theirs:#?}"
    );
    assert_eq!(
        sessions.opened(),
        1,
        "the worker built a harness for a session its own thread holds"
    );
    let asked = operator_rows(&child);
    for n in 0..5 {
        assert!(
            asked.iter().any(|r| r.contains(&format!("question {n}"))),
            "question {n} never reached the child's own turn: {asked:#?}"
        );
    }
    assert!(stub.turns() >= 2, "the child ran its turns");
    registry.close();
    assert!(
        matches!(
            sessions.drain_subagents(PATIENCE),
            letibot_harnessd::sessions::SubagentExit::Waited { .. }
        ),
        "the child left with its hub closed"
    );
}

// ---------------------------------------------------------------------------
// One lifecycle, with an explicit close
// ---------------------------------------------------------------------------

/// A root session opened by the daemon's own `Sessions`, its children parking after `park`.
struct Daemon {
    _dir: TempDir,
    stub: Stub,
    parts: Parts,
    cfg: Config,
    registry: Arc<Registry>,
}

const ROOT: &str = "s-root-lifecycle";

fn a_daemon(tag: &str, park: Option<Duration>) -> Daemon {
    let dir = TempDir::new(tag);
    let path = dir.path.join("sessions.db");
    let parts = parts_for(&config(ROOT, Endpoint::new("127.0.0.1", 1), &path));
    let answer = a_plain_answer_turn(&parts.vocab, "thinking", "done and waiting", 30);
    let stub = Stub::answering(vec![answer]);
    let mut cfg = config(ROOT, stub.endpoint.clone(), &path);
    cfg.child_park_after = park;
    let registry = Registry::new();
    // The daemon's own store source (`cli.rs` installs the same one): it is where a parked
    // child's row is read back from when something reopens it.
    registry.set_source(
        letibot_harnessd::sessions::StoreSessions::open(&cfg).expect("the store opens"),
    );
    registry
        .create(ROOT, "the root", wiring(&cfg))
        .expect("the root is created");
    Daemon {
        _dir: dir,
        stub,
        parts,
        cfg,
        registry,
    }
}

/// [`a_daemon`] with no model behind it: its canned answer is built out of real token ids, so it
/// needs the box's GGUF, and a test that never asks a model does not. The byte vocabulary is then
/// the whole apparatus, which is what lets the idle exit be measured where there is no GGUF.
fn a_daemon_with_no_model(tag: &str) -> Daemon {
    let dir = TempDir::new(tag);
    let path = dir.path.join("sessions.db");
    let mut cfg = config(ROOT, Endpoint::new("127.0.0.1", 1), &path);
    cfg.vocab_gguf = None;
    let parts = parts_for(&cfg);
    let registry = Registry::new();
    registry.set_source(
        letibot_harnessd::sessions::StoreSessions::open(&cfg).expect("the store opens"),
    );
    registry
        .create(ROOT, "the root", wiring(&cfg))
        .expect("the root is created");
    Daemon {
        _dir: dir,
        // Never asked: nothing in the test below starts a turn, and an empty script would be a
        // panic only on the request that never comes.
        stub: Stub::answering(vec![vec![]]),
        parts,
        cfg,
        registry,
    }
}

fn answered(sessions: &Sessions<'_>, handle: &str) -> bool {
    call(
        sessions,
        ROOT,
        "task_result",
        serde_json::json!({"task": handle}),
    )
    .outcome
        == letibot_transcript::ToolOutcome::Ok
}

/// Fifty subagents started and finished leave no thread and no registry entry behind -
/// memwatch's thread census flat across 50 subagents.
#[test]
fn fifty_finished_subagents_leave_no_thread_and_no_registry_entry() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    // Fifty children at once: ~6 descriptors each for the store and its corpus, plus a socket per
    // turn - `room`'s note has the measurement, and the limit this box starts a run with is small.
    let Some(_) = room::room_for("fifty concurrent subagents", 512) else {
        return;
    };
    let _one = serial();
    let d = a_daemon("harnessd-fifty", Some(Duration::from_millis(300)));
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    drive_worker(&mut sessions, &d.registry, Duration::from_millis(50));
    let threads_before = (threads_named("subagent"), threads_named("letibot-deadlin"));
    let rss_before = rss_kib();

    let handles: Vec<String> = (0..50)
        .map(|n| spawn(&sessions, ROOT, &format!("task number {n}")))
        .collect();
    wait_until("all fifty children to answer", || {
        handles.iter().all(|h| answered(&sessions, h))
    });
    let threads_peak = (threads_named("subagent"), threads_named("letibot-deadlin"));
    let rss_peak = rss_kib();

    let began = Instant::now();
    while began.elapsed() < PATIENCE
        && (d.registry.len() > 1
            || threads_named("subagent") > threads_before.0
            || threads_named("letibot-deadlin") > threads_before.1)
    {
        drive_worker(&mut sessions, &d.registry, Duration::from_millis(50));
    }
    let threads_after = (threads_named("subagent"), threads_named("letibot-deadlin"));
    eprintln!(
        "threads (subagent, deadline): before {threads_before:?}, all answered {threads_peak:?}, \
         after parking {threads_after:?}; rss KiB: before {rss_before}, peak {rss_peak}, after {}; \
         registry entries after: {}; stub turns: {}",
        rss_kib(),
        d.registry.len(),
        d.stub.turns()
    );
    assert_eq!(
        d.registry.len(),
        1,
        "a finished subagent's entry stayed in the registry: {:?}",
        d.registry
            .list()
            .iter()
            .map(|b| b.session_id.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        threads_after, threads_before,
        "threads were left behind by finished subagents (peak {threads_peak:?})"
    );
    assert_eq!(
        sessions.opened(),
        1,
        "the worker holds the root and nothing else"
    );
    // And each child still answers for what it did: the slot outlives the thread.
    assert!(handles.iter().all(|h| answered(&sessions, h)));
    d.registry.close();
}

/// A stopped child's hub is gone: a wake is answered as gone, not `HandedOn` into a hub nobody
/// reads, and the parent's message reopens it from the store. Before the guard, a child that left `serve_child` on
/// a stop kept its hub registered
#[test]
fn a_wake_or_a_message_to_a_closed_child_is_answered_gone() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    // Parking off: this is the STOP exit, not the idle one.
    let d = a_daemon("harnessd-gone", None);
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    drive_worker(&mut sessions, &d.registry, Duration::from_millis(50));
    let handle = spawn(&sessions, ROOT, "answer, then wait");
    wait_until("the child to answer", || answered(&sessions, &handle));
    let hub = d.registry.get(&handle).expect("a parked child is live");
    hub.submit(
        letibot_sessionlog::hub::DAEMON_SUBMITTER,
        "stop-it",
        0,
        CommandKind::Interrupt {
            reason: "the parent is done with it".into(),
            by: letibot_sessionlog::stop::StopCause::Parent,
        },
    );
    wait_until("the stopped child to leave the registry", || {
        d.registry.get(&handle).is_none()
    });
    assert!(hub.is_closed(), "the stopped child's hub was left open");

    let woke = sessions.wake(&handle);
    assert!(
        matches!(woke, Outcome::Ignored),
        "a wake for a child that is gone was not answered as gone"
    );
    let said = call(
        &sessions,
        ROOT,
        "task_message",
        serde_json::json!({"task": handle, "text": "are you there?"}),
    );
    // The parent's own message is not a wake into nothing: the child's session is in the store, so
    // the message reopens it there, the way a parked child is reopened.
    assert_eq!(
        said.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "a message to a stopped child of this session was refused: {}",
        said.payload
    );
    assert!(said.payload.contains("reopened"), "{}", said.payload);
    d.registry.close();
}

/// A parked child comes back for the next message, and parks again - the idle-child policy's
/// other half: parking is store-only, not an end (`Config::child_park_after`).
#[test]
fn a_message_to_a_parked_child_reopens_it_from_the_store() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    let d = a_daemon("harnessd-reopen", Some(Duration::from_millis(300)));
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    drive_worker(&mut sessions, &d.registry, Duration::from_millis(50));
    let handle = spawn(&sessions, ROOT, "answer, then wait");
    wait_until("the child to answer", || answered(&sessions, &handle));
    wait_until("the idle child to park", || {
        d.registry.get(&handle).is_none()
    });

    let said = call(
        &sessions,
        ROOT,
        "task_message",
        serde_json::json!({"task": handle, "text": "one more thing"}),
    );
    assert_eq!(
        said.outcome,
        letibot_transcript::ToolOutcome::Ok,
        "a message to a parked child was refused: {}",
        said.payload
    );
    assert!(said.payload.contains("reopened"), "{}", said.payload);
    let turns_before = d.stub.turns();
    let began = Instant::now();
    while began.elapsed() < PATIENCE && d.stub.turns() == turns_before {
        drive_worker(&mut sessions, &d.registry, Duration::from_millis(50));
    }
    assert!(
        d.stub.turns() > turns_before,
        "the reopened child never ran the turn the message started"
    );
    let reopened = d.registry.get(&handle).expect("reopened into the registry");
    assert_eq!(
        reopened.owner(),
        letibot_sessionlog::hub::Owner::Worker,
        "a reopened child is the worker's, like every resumed session"
    );
    assert!(
        reopened.retained().iter().any(|e| matches!(
            &e.event,
            SessionEvent::TranscriptContent { item, .. } | SessionEvent::TranscriptAppended { item: Some(item), .. }
                if matches!(&**item, TranscriptItem::User { speaker: Speaker::Agent, parts }
                    if parts.iter().any(|p| matches!(p, UserPart::Text { text } if text.contains("one more thing"))))
        )),
        "the parent's words are on the reopened child's log as an agent's"
    );
    // And it parks again under the worker's half of the policy.
    let began = Instant::now();
    while began.elapsed() < PATIENCE && d.registry.get(&handle).is_some() {
        drive_worker(&mut sessions, &d.registry, Duration::from_millis(50));
    }
    assert!(
        d.registry.get(&handle).is_none(),
        "the reopened child never parked again"
    );
    assert_eq!(
        sessions.opened(),
        1,
        "the worker let go of the reopened child"
    );
    d.registry.close();
}

// ---------------------------------------------------------------------------
// Opening a session reads no list of the store
// ---------------------------------------------------------------------------

/// A store source that counts how often the WHOLE store is listed.
///
/// Every other read a `SessionSource` offers is FORWARDED to the store, which answers it from its
/// own index: the trait's defaults are `self.list()` filtered in memory, so a double that let them
/// stand would count a door's single-session `lookup` as a full scan of the store and fail this test
/// over a read the product never scans for.
struct CountingSource {
    inner: Arc<letibot_harnessd::sessions::StoreSessions>,
    lists: std::sync::atomic::AtomicUsize,
}

impl letibot_sessionlog::registry::SessionSource for CountingSource {
    fn list(&self) -> Vec<letibot_sessionlog::registry::StoredBrief> {
        self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        letibot_sessionlog::registry::SessionSource::list(&*self.inner)
    }

    fn lookup(&self, session_id: &str) -> Option<letibot_sessionlog::registry::StoredBrief> {
        letibot_sessionlog::registry::SessionSource::lookup(&*self.inner, session_id)
    }

    fn children_of(&self, parent_id: &str) -> Vec<letibot_sessionlog::registry::StoredBrief> {
        letibot_sessionlog::registry::SessionSource::children_of(&*self.inner, parent_id)
    }

    fn starters(&self) -> Vec<(String, String)> {
        letibot_sessionlog::registry::SessionSource::starters(&*self.inner)
    }
}

/// Opening a session costs no full scan of the store on the worker.
#[test]
fn opening_a_session_lists_nothing_from_the_store() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    let dir = TempDir::new("harnessd-no-scan");
    let path = dir.path.join("sessions.db");
    let parts = parts_for(&config(ROOT, Endpoint::new("127.0.0.1", 1), &path));
    let cfg = config(ROOT, Endpoint::new("127.0.0.1", 1), &path);
    let registry = Registry::new();
    let source = Arc::new(CountingSource {
        inner: letibot_harnessd::sessions::StoreSessions::open(&cfg).expect("the store opens"),
        lists: std::sync::atomic::AtomicUsize::new(0),
    });
    registry.set_source(source.clone());
    registry
        .create(ROOT, "the root", wiring(&cfg))
        .expect("the root is created");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the daemon opens");
    registry
        .create("s-a-second-session", "another", wiring(&cfg))
        .expect("created");
    let before = source.lists.load(std::sync::atomic::Ordering::SeqCst);
    sessions.open("s-a-second-session").expect("it opens");
    let scans = source.lists.load(std::sync::atomic::Ordering::SeqCst) - before;
    assert_eq!(
        scans, 0,
        "opening one session listed the whole store {scans} time(s) on the worker"
    );
    registry.close();
}

// ---------------------------------------------------------------------------
// The idle exit - a daemon nothing needs leaves (`Config::idle_exit_after`)
// ---------------------------------------------------------------------------

/// A daemon with nothing to do exits after its window, and a head attached holds it up for
/// as long as it is attached - through the daemon's own `Sessions`, a real hub and a real
/// attach.
#[test]
fn a_daemon_nothing_needs_exits_after_its_window_and_a_head_holds_it_up() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    let window = Duration::from_millis(800);
    let mut d = a_daemon("harnessd-idle-exit", None);
    d.cfg.idle_exit_after = Some(window);
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    // The window is armed by this, the first look, and not by the open - so what is asserted is
    // arithmetic against a clock the test took, not how fast this box opened a session.
    assert!(
        sessions
            .daemon_idle_at()
            .is_some_and(|at| at <= Instant::now()),
        "an unarmed idle exit makes the daemon's first look due at once"
    );
    let armed_at = Instant::now();
    assert!(
        !sessions.idle_exit_due(),
        "a daemon whose first look finds nothing to do is not due at that look"
    );
    let deadline = sessions
        .idle_exit_deadline()
        .expect("the first look armed a window");
    assert!(
        deadline >= armed_at + window,
        "the first look arms a whole window: {deadline:?} came before {armed_at:?} + {window:?}"
    );
    assert!(
        sessions.daemon_idle_at().is_some_and(|at| at <= deadline),
        "and the loop wakes for it"
    );
    let hub = d.registry.get(ROOT).expect("the root's hub");
    let head = hub.attach("tui", "test", Caps::default(), 0);
    assert!(
        support::wait::wait_until(PATIENCE, || sessions.idle_exit_refusal().is_some()),
        "a head attached was never named as what holds the daemon up, after {window:?}"
    );
    assert_eq!(
        sessions.idle_exit_refusal(),
        Some(format!("{ROOT} has a head attached"))
    );
    assert!(!sessions.idle_exit_due(), "a head attached holds it up");
    let registry = d.registry.clone();
    let row = || {
        registry
            .settings(ROOT)
            .into_iter()
            .find(|r| r.key == letibot_sessionlog::registry::IDLE_EXIT_KEY)
            .map(|r| r.value)
    };
    assert_eq!(
        row(),
        Some(format!("held: {ROOT} has a head attached")),
        "a head's settings say what holds the daemon"
    );
    hub.detach(&head.head_id);
    let _ = sessions.idle_exit_due();
    assert_eq!(row().as_deref(), Some("nothing holds it"));
    assert_eq!(sessions.idle_exit_refusal(), None, "nothing holds it now");
    // The look that found the head re-armed the window from itself, so the head going does not make
    // the daemon due at once: the window is counted again from that look.
    assert!(
        !sessions.idle_exit_due(),
        "a look that found it busy re-armed the window from itself"
    );
    // And a whole window with nothing to do is due. Waited for rather than slept: a sleep that
    // overshoots on a loaded box is the box's lateness, not the daemon's.
    let began = Instant::now();
    while !sessions.idle_exit_due() {
        assert!(
            began.elapsed() < PATIENCE,
            "a daemon with nothing to do never became due"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    d.registry.close();
}

/// A session owed a turn holds the daemon before the turn starts: the idle and the update exit
/// both ask this, and either would end the daemon with a prompt still queued.
#[test]
fn a_session_owed_a_turn_holds_the_daemon() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-owed-turn");
    let sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    assert_eq!(sessions.idle_exit_refusal(), None, "nothing holds it yet");
    let hub = d.registry.get(ROOT).expect("the root's hub");
    assert!(hub.wake_its_own_reader(), "the wake is taken");
    assert_eq!(
        sessions.idle_exit_refusal(),
        Some(format!("{ROOT} is owed a turn"))
    );
    d.registry.close();
}

/// `--idle-exit 0` keeps the daemon up - never due, however long it sits with nothing to do.
#[test]
fn a_daemon_with_no_idle_window_never_exits_on_its_own() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let _one = serial();
    let mut d = a_daemon("harnessd-no-idle-exit", None);
    d.cfg.idle_exit_after = None;
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    // A negative check: nothing later than this look can be watched for, so it waits a moment
    // and says the daemon stayed up. It can pass falsely under load, never fail falsely.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(sessions.idle_exit_refusal(), None, "nothing holds it");
    assert!(!sessions.idle_exit_due(), "and still it stays");
    d.registry.close();
}

/// A package daemon's review pass runs whether or not its queue moves, and the gatekeeper's own
/// board is not the daemon's activity: with nothing else on the box it still leaves after its
/// window.
#[test]
fn a_package_daemon_with_only_its_gatekeeper_idles_out() {
    let _one = serial();
    let window = Duration::from_millis(600);
    let mut d = a_daemon_with_no_model("harnessd-idle-gatekeeper");
    d.cfg.idle_exit_after = Some(window);
    // The reviewers' tree is this fixture's own, and not named `CLONES_DIR`: the pass then sweeps
    // nothing, and can never sweep a sibling's or the box's own.
    let scratch = d._dir.path.clone();
    d.cfg.review_clones = Some(scratch.join("review-clones"));
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    assert!(
        sessions
            .ensure_gatekeeper()
            .expect("the review queue's session opens"),
        "the queue's session has to be there: its own bookkeeping is what this test is about"
    );
    let queue = sessions.review_session().to_string();
    let hub = d.registry.get(&queue).expect("the queue's own hub");
    let began = Instant::now();
    let mut passes = 0;
    let mut due = false;
    while began.elapsed() < PATIENCE {
        // The daemon's idle pass in its own order: the review pass on its clock, and then the look
        // that decides whether anything still needs the daemon.
        if sessions.reviews_due() {
            sessions
                .ensure_gatekeeper()
                .expect("the queue's session stays open");
            sessions.fill_gatekeeper_board();
            sessions.serve_reviews();
            passes += 1;
        }
        // And a write on the queue session's own log, which is what a pass over a queue that is
        // not moving makes - said here rather than counted, so the test measures the idle clock
        // and not whether this fixture's pass happened to write anything.
        hub.publish(SessionEvent::TodosUpdated { todos: Vec::new() });
        if sessions.idle_exit_due() {
            due = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(passes > 0, "the review pass has to have run: {passes}");
    assert!(
        due,
        "a daemon whose only company is its gatekeeper's own board never idled out of its \
         {window:?} window"
    );
    assert!(
        d.registry.get(&queue).is_some(),
        "the queue's session is a session, not a reason to keep the daemon up"
    );
    d.registry.close();
}

/// A turn whose tool call outlasts the idle TTL is not idle. `rounds` holds a `LeaseBeat` for the
/// whole turn; here the call is a sleep longer than the TTL, with the lease stale when it starts,
/// and the pass that runs during it keeps the owner. The same pass after the turn closes it.
#[test]
fn a_turn_whose_tool_call_outlasts_the_idle_ttl_is_not_reaped() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-long-call");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let ttl = 400;
    let now = letibot_metrics::now_ms() as i64;
    let mut owner = letibot_tokencore::store::OwnerRow::live(
        ROOT,
        letibot_tokencore::store::OwnerKind::Package,
        Some("/tmp".into()),
        now - 10 * ttl,
    );
    owner.idle_ttl_ms = Some(ttl);
    store.put_owner(&owner).expect("the owner row");

    let beat = letibot_harnessd::reap_pass::LeaseBeat::start(d.cfg.store_at().as_ref(), ROOT);
    assert!(beat.beating(), "an owner with an idle TTL gets a beat");
    // The tool call: longer than the TTL, with nothing else touching the lease. The interval is the
    // lease's own TTL on the wall clock, so this sleep IS the elapsed time the pass must overlook.
    std::thread::sleep(Duration::from_millis(3 * ttl as u64));
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(
        store.owner(ROOT).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Live,
        "a turn in flight was reaped as idle: {acts:?}"
    );

    // The turn ends, the beat stops, and the idle clock runs out.
    drop(beat);
    std::thread::sleep(Duration::from_millis(3 * ttl as u64));
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(
        store.owner(ROOT).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Closed,
        "with no turn running the idle close happens: {acts:?}"
    );
    d.registry.close();
}

/// A session past its hard TTL is not closed under a turn or a prompt it is owed; with neither,
/// the next pass closes it. The turn's rows live in memory until it settles.
#[test]
fn a_hard_ttl_waits_for_the_turn_and_the_prompt_behind_it() {
    use letibot_sessionlog::activity::{Activity, Waiting};
    use letibot_tokencore::store::{OwnerKind, OwnerRow, OwnerState};
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-hard-ttl");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let day = 24 * 60 * 60 * 1000;
    let now = letibot_metrics::now_ms() as i64;
    let child = format!("{ROOT}-sub-1");
    let mut owner = OwnerRow::live(&child, OwnerKind::Subagent, Some("/tmp".into()), now);
    owner.parent_id = Some("cc-053ad213".into());
    owner.idle_ttl_ms = Some(30 * 60 * 1000);
    owner.hard_ttl_ms = Some(day);
    owner.live_since_ms = Some(now - day - 1);
    store.put_owner(&owner).expect("the owner row");
    let hub = a_child_hub(&d, &child, "cc-053ad213");
    let state = || store.owner(&child).unwrap().unwrap().state;

    hub.publish(SessionEvent::TurnStarted {
        turn_id: "t-1".into(),
        model: "test-model".into(),
        ledger_head: "0000".into(),
        began_ms: Some(now as u64),
    });
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(state(), OwnerState::Live, "closed mid-turn: {acts:?}");

    hub.publish(SessionEvent::TurnInterrupted {
        turn_id: "t-1".into(),
        reason: "the provider went away".into(),
        partial_kept: false,
        park: None,
    });
    assert!(hub.wake_its_own_reader(), "the resend's wake is taken");
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(state(), OwnerState::Live, "closed owing a turn: {acts:?}");

    // A held session waiting on its own job is working; the same job with nobody attached is not
    // a hold, since a job that never ends would keep the session for ever.
    let _ = hub.take_own_work();
    let head = hub.attach("letibot-mcp", "test", Caps::default(), 0);
    hub.set_activity(Activity::of(vec![Waiting::Job("j-1".into())]));
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(state(), OwnerState::Live, "closed under its job: {acts:?}");

    hub.detach(&head.head_id);
    hub.set_activity(Activity::of(vec![Waiting::Job("j-1".into())]));
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(state(), OwnerState::Closed, "the bound is gone: {acts:?}");
    d.registry.close();
}

/// A package whose work landed is archived by the daemon's own pass once nothing holds it -
/// not while a head is attached - with its reason and its rows kept.
#[test]
fn a_settled_package_is_archived_by_the_daemon_once_its_head_goes() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-auto-archive");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    store
        .set_session_origin(ROOT, "package")
        .expect("a package");
    let now = letibot_metrics::now_ms() as i64;
    let mut owner = letibot_tokencore::store::OwnerRow::live(
        ROOT,
        letibot_tokencore::store::OwnerKind::Package,
        Some("/tmp".into()),
        now,
    );
    owner.state = letibot_tokencore::store::OwnerState::Settled;
    owner.landed_sha = Some("89abcdef01234567".into());
    owner.settled_ms = Some(now);
    store.put_owner(&owner).expect("the owner row");
    let rows_before = store.session(ROOT).unwrap().unwrap().items;

    let hub = d.registry.get(ROOT).expect("the root's hub");
    let head = hub.attach("letibot-mcp", "test", Caps::default(), 0);
    let said = letibot_harnessd::reap_pass::auto_archive(&store, &d.registry, now);
    assert!(said.is_empty(), "archived with a head attached: {said:?}");
    assert!(store.session(ROOT).unwrap().unwrap().archived_ms.is_none());

    hub.detach(&head.head_id);
    let said = letibot_harnessd::reap_pass::auto_archive(&store, &d.registry, now);
    assert_eq!(said.len(), 1, "{said:?}");
    let row = store.session(ROOT).unwrap().expect("the row stays");
    assert_eq!(row.archived_reason.as_deref(), Some("landed 89abcdef"));
    assert!(row.archived_ms.is_some());
    assert_eq!(row.items, rows_before, "archiving touched the conversation");
    assert!(
        d.registry.get(ROOT).is_some(),
        "archive only hides: the daemon still serves the session"
    );
    let again = letibot_harnessd::reap_pass::auto_archive(&store, &d.registry, now);
    assert!(again.is_empty(), "archived twice: {again:?}");
    d.registry.close();
}

/// A package session is held live while a bridge head is attached, is `closed` after its idle
/// TTL once the head goes (notice first, daemon let go), and sending to it reopens it with its
/// transcript intact.
///
/// The notice is not a conversation row: this pass holds no ledger, so it goes to the status line
/// (`idle_closing`) and the journal, and the conversation keeps exactly the rows the model was sent.
#[test]
fn an_attached_head_holds_a_package_and_it_closes_once_the_head_goes() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-idle");
    let sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");

    // The session is a PACKAGE on a ten-minute idle clock, told five minutes before the close.
    // The first pass falls inside that heads-up window; the second, with the lease moved back, is
    // the one that closes it - which is the order the design has them in, said by the journal.
    let now = letibot_metrics::now_ms() as i64;
    let ttl = 10 * 60 * 1000;
    let mut owner = letibot_tokencore::store::OwnerRow::live(
        ROOT,
        letibot_tokencore::store::OwnerKind::Package,
        Some("/tmp".into()),
        now - ttl + 60_000,
    );
    owner.idle_ttl_ms = Some(ttl);
    store.put_owner(&owner).expect("the owner row");

    // A bridge head is attached: the daemon's own pass renews the lease, so no notice and no close.
    let hub = d.registry.get(ROOT).expect("the root's hub");
    let head = hub.attach("letibot-mcp", "test", Caps::default(), 0);
    assert!(hub.attached_heads() > 0);
    assert_eq!(
        sessions.idle_exit_refusal(),
        Some(format!("{ROOT} has a head attached")),
        "before the reap, the attached head holds the daemon"
    );
    let rows_before = store
        .session(ROOT)
        .expect("a read")
        .expect("the session row")
        .items;
    store
        .put_owner(&letibot_tokencore::store::OwnerRow {
            lease_ms: now - ttl - 60_000,
            ..owner.clone()
        })
        .expect("a stale lease");
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    let held = store.owner(ROOT).unwrap().unwrap();
    assert_eq!(
        held.state,
        letibot_tokencore::store::OwnerState::Live,
        "an attached head did not hold the package: {acts:?}"
    );
    assert!(held.lease_ms >= now, "the pass renewed the lease: {acts:?}");
    hub.detach(&head.head_id);
    store
        .put_owner(&owner)
        .expect("the lease back in the heads-up window");

    // The pass inside the heads-up window: the notice, and no close.
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert!(
        acts.iter()
            .any(|l| l.contains("plan") && l.contains("closing in")),
        "the notice comes first and is recorded: {acts:?}"
    );
    assert_eq!(
        store.owner(ROOT).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Live,
        "the notice is not the close: {acts:?}"
    );

    // And the pass that closes it, the idle clock having run out.
    store
        .put_owner(&letibot_tokencore::store::OwnerRow {
            lease_ms: now - ttl - 60_000,
            ..owner.clone()
        })
        .expect("the clock moved on");
    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert!(
        acts.iter().any(|l| l.contains("close")),
        "the close is recorded: {acts:?}"
    );
    let journal = store.reap_events_of(ROOT).expect("the journal");
    let notice_at = journal
        .iter()
        .position(|e| e.kind.as_deref() == Some("notice"));
    let close_at = journal.iter().position(|e| e.act == "close");
    assert!(
        notice_at.is_some_and(|n| close_at.is_some_and(|c| n < c)),
        "the notice is in the journal before the close: {journal:?}"
    );
    assert_eq!(
        store.owner(ROOT).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Closed,
        "the owner row is closed: {acts:?}"
    );

    // Its daemon has let go of it: the session left the registry and nothing holds the daemon up.
    assert!(
        d.registry.get(ROOT).is_none(),
        "the daemon still holds the session it closed"
    );
    assert_eq!(
        sessions.idle_exit_refusal(),
        None,
        "a closed owner still holds the daemon"
    );

    // Nothing was deleted: the rows are the ones the model was sent, and the journal says why.
    assert_eq!(
        store.session(ROOT).unwrap().unwrap().items,
        rows_before,
        "the close wrote or removed a conversation row"
    );
    assert!(
        store
            .reap_events_of(ROOT)
            .expect("the journal")
            .iter()
            .any(|e| e.act == "close" && e.said.contains("idle")),
        "the journal names the idle close"
    );

    // And `leticode_send`'s door - an open - moves it back to `live` on the same row, with its
    // transcript whole.
    let reopened = letibot_tools::lifecycle::owner_for_open(
        &store,
        ROOT,
        letibot_tokencore::store::OwnerKind::Package,
        Some("/tmp".into()),
        letibot_metrics::now_ms() as i64,
    )
    .expect("the reopen's row");
    assert_eq!(reopened.state, letibot_tokencore::store::OwnerState::Live);
    assert!(
        reopened.closed_ms.is_some(),
        "the first close stays on the row a reopen brought back: it is a fact"
    );
    store.put_owner(&reopened).expect("the reopen");
    assert_eq!(
        store.session(ROOT).unwrap().unwrap().items,
        rows_before,
        "reopening lost the conversation"
    );
    d.registry.close();
}

/// `id` as a package on a `ttl` idle clock with its lease aged to `lease`: a session quiet past its
/// own bound, which is what a close fires on unless something renews it.
fn an_idle_package(store: &letibot_tokencore::store::Store, id: &str, ttl: i64, lease: i64) {
    let mut owner = letibot_tokencore::store::OwnerRow::live(
        id,
        letibot_tokencore::store::OwnerKind::Package,
        Some("/tmp".into()),
        lease,
    );
    owner.idle_ttl_ms = Some(ttl);
    store.put_owner(&owner).expect("the owner row");
}

/// The owner row of a CHILD session, as `Harness::open` writes one for a session started at a
/// parent's request: the kind a child carries and the parent edge the reaper walks. A child with no
/// row is invisible to a pass, which reads the tree out of the store and not out of a daemon.
fn a_child_row(store: &letibot_tokencore::store::Store, child: &str, parent: &str, lease: i64) {
    let mut row = letibot_tokencore::store::OwnerRow::live(
        child,
        letibot_tokencore::store::OwnerKind::Subagent,
        Some("/tmp".into()),
        lease,
    );
    row.parent_id = Some(parent.to_string());
    row.idle_ttl_ms = Some(30 * 60 * 1000);
    store.put_owner(&row).expect("the child's owner row");
}

/// A child hub of this daemon's registry with its parent edge - the shape a child's open adopts.
fn a_child_hub(d: &Daemon, child: &str, parent: &str) -> Arc<Hub> {
    d.registry
        .create_under(child, "the child", wiring(&d.cfg), Some(parent.to_string()))
        .expect("the child's hub")
}

/// A child that is turning holds its parent: the close of an idle session takes its children with
/// it ("a child's compute does not outlive it"), so an idle parent destroyed the turn the operator
/// was watching. The child's turn renews the parent's lease, which is what idleness is measured
/// from; a child that has answered and gone quiet holds nothing.
#[test]
fn a_root_past_its_idle_ttl_is_not_closed_while_its_child_turns() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-child-turn");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let now = letibot_metrics::now_ms() as i64;
    let ttl = 10 * 60 * 1000;
    an_idle_package(&store, ROOT, ttl, now - ttl - 60_000);
    let child = format!("{ROOT}-sub-1");
    a_child_row(&store, &child, ROOT, now - ttl - 60_000);
    let hub = a_child_hub(&d, &child, ROOT);
    hub.publish(SessionEvent::TurnStarted {
        turn_id: "t-child".into(),
        model: "test-model".into(),
        ledger_head: "0000".into(),
        began_ms: Some(now as u64),
    });

    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    let held = store.owner(ROOT).unwrap().unwrap();
    assert_eq!(
        held.state,
        letibot_tokencore::store::OwnerState::Live,
        "a root whose child was turning was closed for idleness: {acts:?}"
    );
    assert!(
        held.lease_ms >= now,
        "the child's turn did not renew the parent's lease, so the next pass closes it: {acts:?}"
    );
    assert!(
        !acts.iter().any(|l| l.contains("closing in")),
        "a tree that is working was told it was closing: {acts:?}"
    );
    assert_eq!(
        store.owner(&child).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Live,
        "the child that was turning was closed with its parent: {acts:?}"
    );
    d.registry.close();
}

/// The same fact across daemons: a child this daemon does not serve - no hub in this registry -
/// holding an open job still holds its parent. The renewal may not ask a daemon anything, but the
/// job is a store row, and it is the same `busy` the closer asks before it fires.
#[test]
fn a_root_is_not_closed_while_a_child_holds_an_open_job() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-child-job");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let now = letibot_metrics::now_ms() as i64;
    let ttl = 10 * 60 * 1000;
    an_idle_package(&store, ROOT, ttl, now - ttl - 60_000);
    let child = format!("{ROOT}-sub-1");
    a_child_row(&store, &child, ROOT, now - ttl - 60_000);
    assert!(
        d.registry.get(&child).is_none(),
        "this test is the child that is in no hub here"
    );
    let mut job = letibot_tokencore::store::ProcessRecord::starting(&child, "j1", None, 4242);
    job.state = letibot_tokencore::store::ProcState::Running;
    store.put_process(&job).expect("the child's open job");

    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    let held = store.owner(ROOT).unwrap().unwrap();
    assert_eq!(
        held.state,
        letibot_tokencore::store::OwnerState::Live,
        "a root whose child holds a running job was closed for idleness: {acts:?}"
    );
    assert!(
        held.lease_ms >= now,
        "the child's job did not renew the parent's lease: {acts:?}"
    );
    d.registry.close();
}

/// Two levels down is the same fact: a grandchild's turn holds its parent AND its grandparent, so
/// the renewal walks the parent chain rather than one edge.
#[test]
fn a_root_is_not_closed_while_a_grandchild_turns() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-grandchild");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let now = letibot_metrics::now_ms() as i64;
    let ttl = 10 * 60 * 1000;
    an_idle_package(&store, ROOT, ttl, now - ttl - 60_000);
    let child = format!("{ROOT}-sub-1");
    a_child_row(&store, &child, ROOT, now - ttl - 60_000);
    let grandchild = format!("{child}-sub-1");
    a_child_row(&store, &grandchild, &child, now - ttl - 60_000);
    let hub = a_child_hub(&d, &grandchild, &child);
    hub.publish(SessionEvent::TurnStarted {
        turn_id: "t-grandchild".into(),
        model: "test-model".into(),
        ledger_head: "0000".into(),
        began_ms: Some(now as u64),
    });

    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    for id in [ROOT, child.as_str()] {
        let held = store.owner(id).unwrap().unwrap();
        assert_eq!(
            held.state,
            letibot_tokencore::store::OwnerState::Live,
            "`{id}` was closed for idleness while a session two levels below it was turning: \
             {acts:?}"
        );
        assert!(
            held.lease_ms >= now,
            "`{id}`'s lease was not renewed by the grandchild's turn: {acts:?}"
        );
    }
    d.registry.close();
}

/// The other side of the rule: a child that answered and went quiet holds nothing, so an idle
/// parent idles out - and the close says what it checked, which now names the tree.
#[test]
fn a_root_whose_child_answered_and_went_quiet_is_closed_for_idleness() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-child-quiet");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let now = letibot_metrics::now_ms() as i64;
    let ttl = 10 * 60 * 1000;
    an_idle_package(&store, ROOT, ttl, now - ttl - 60_000);
    let child = format!("{ROOT}-sub-1");
    a_child_row(&store, &child, ROOT, now - ttl - 60_000);
    // The child's hub is here and its turn is over: nothing of its own is running either.
    let _hub = a_child_hub(&d, &child, ROOT);

    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(
        store.owner(ROOT).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Closed,
        "a root with a quiet child was kept alive: {acts:?}"
    );
    let journal = store.reap_events_of(ROOT).expect("the journal");
    assert!(
        journal.iter().any(|e| {
            e.act == "close"
                && e.said
                    .contains("no job of its own or of a session it started")
        }),
        "the idle close does not say what it checked: {journal:?}"
    );
    d.registry.close();
}

/// A package whose daemon record names this very daemon is idle-closed by this daemon's own pass.
/// The reaper never signals itself, so the close goes through the registry instead: the owner
/// ends `closed` rather than stuck `closing` with its jobs killed on every later pass.
#[test]
fn an_idle_package_whose_repo_names_its_own_daemon_still_closes() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reap-self");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");

    // This process's own runtime record, the way the launcher writes one, for a repo of its own.
    let runtime = d._dir.path.join("run");
    let repo = d._dir.path.join("repo");
    std::fs::create_dir_all(runtime.join("letibot")).expect("the rundir");
    std::fs::create_dir_all(&repo).expect("the repo");
    std::fs::write(
        runtime.join("letibot").join("self.json"),
        serde_json::json!({
            "workspace": repo.display().to_string(),
            "pid": std::process::id(),
            "socket": "",
        })
        .to_string(),
    )
    .expect("the record");
    // The runtime dir is this test's own for its whole run: the reap pass resolves it under the
    // one env lock, so a parallel test cannot move it between the record and the pass.
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("XDG_RUNTIME_DIR", &runtime);

    let now = letibot_metrics::now_ms() as i64;
    let ttl = 10 * 60 * 1000;
    let mut owner = letibot_tokencore::store::OwnerRow::live(
        ROOT,
        letibot_tokencore::store::OwnerKind::Package,
        Some(repo.display().to_string()),
        now - ttl - 60_000,
    );
    owner.idle_ttl_ms = Some(ttl);
    store.put_owner(&owner).expect("the owner row");
    let first = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    let second = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");
    assert_eq!(
        store.owner(ROOT).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Closed,
        "first: {first:?}\nsecond: {second:?}"
    );
    assert!(
        d.registry.get(ROOT).is_none(),
        "the daemon still serves the session it closed"
    );
    d.registry.close();
}

// ---------------------------------------------------------------------------
// The daemon's own close settles the CLOSED session's own record
// ---------------------------------------------------------------------------

/// The row a spawn writes for a child session, in `state` with the cause `cause`: this daemon's
/// instance and a spec a resume can read back. `running` with no cause is the shape a session a
/// parent started over MCP kept for its whole life, because the settlement is the child thread's and
/// that thread never exists for a session the worker holds.
fn a_spawn_row(
    store: &letibot_tokencore::store::Store,
    child: &str,
    parent: &str,
    instance: &str,
    state: &str,
    cause: Option<&str>,
) {
    store
        .put_subagent_run(&letibot_tokencore::store::SubagentRun {
            child_id: child.into(),
            parent_id: parent.into(),
            state: state.into(),
            prompt: format!("the task of {child}"),
            spec_json: letibot_harnessd::subagent_record::RecordedSpec::of(
                &letibot_tools::builtins::task::TaskSpec::default(),
            )
            .to_json(),
            instance: instance.into(),
            resumes: 0,
            outcome: None,
            later_answer: None,
            delivered: false,
            stopped_by: cause.map(str::to_string),
            started_ms: 1,
            updated_ms: 1,
        })
        .expect("the spawn's row");
}

/// Park every idle child the worker holds, and say so when it never did: the close under test is the
/// worker's own idle-child policy, with no turn, no head and nobody asking.
fn park_the_idle_children(sessions: &mut Sessions<'_>, registry: &Registry, ids: &[&str]) {
    let began = Instant::now();
    while began.elapsed() < PATIENCE && ids.iter().any(|id| registry.get(id).is_some()) {
        sessions.park_idle_children();
        std::thread::sleep(Duration::from_millis(20));
    }
    for id in ids {
        assert!(
            registry.get(id).is_none(),
            "`{id}` was never parked, so this says nothing about its row"
        );
    }
}

/// Ask the resume door what it makes of a row: the daemon asking is not holding the session, and
/// `writer_up` is whether a daemon is beating on the box. `None` is the door taking the row.
fn resume_refusal(
    row: &letibot_tokencore::store::SubagentRun,
    instance: &str,
    writer_up: bool,
) -> Option<String> {
    letibot_harnessd::subagent_record::resumable(row, instance, false, writer_up, |_| true).err()
}

/// The worker's own idle close of a child session leaves that session's row settled with
/// `daemon:close`, which is the one cause a resume accepts from a daemon that is still up. Before
/// this the row said `running` for the session's whole life: the settlement belongs to the child's
/// thread, and a session the worker holds has no thread and no slot.
#[test]
fn a_child_session_closed_by_the_daemon_leaves_a_row_a_resume_accepts() {
    let _one = serial();
    let mut d = a_daemon_with_no_model("harnessd-parked-child-row");
    d.cfg.child_park_after = Some(Duration::from_millis(5));
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let child = format!("{ROOT}-sub-1");
    a_child_row(&store, &child, ROOT, letibot_metrics::now_ms() as i64);
    a_spawn_row(&store, &child, ROOT, d.registry.instance(), "running", None);
    let _hub = a_child_hub(&d, &child, ROOT);
    sessions.open(&child).expect("the worker opens its child");

    park_the_idle_children(&mut sessions, &d.registry, &[&child]);

    let row = store
        .subagent_run(&child)
        .unwrap()
        .expect("the row is where the spawn left it");
    assert_ne!(
        row.state, "running",
        "the daemon closed its own child session and left the row saying `running`"
    );
    assert_eq!(row.stopped_by.as_deref(), Some("daemon:close"), "{row:?}");
    // Both refusals a `running` row produces are gone: this daemon's own instance, and another
    // daemon still beating on the box. `task_resume` answers through this same door.
    for (instance, writer_up) in [(d.registry.instance(), false), ("another-daemon", true)] {
        if let Some(why) = resume_refusal(&row, instance, writer_up) {
            panic!(
                "a resume refused the row the daemon's own close settled (instance `{instance}`, \
                 writer up {writer_up}): {why}"
            );
        }
    }
    d.registry.close();
}

/// The reaper's half: the same close, decided from the store by a daemon that is up, on a session it
/// held. A pass that leaves the child's row `running` after closing the session is the report the
/// operator met - `task_resume` answers "is running under a daemon that is still up" and the child is
/// unreachable while that daemon lives.
#[test]
fn a_child_session_the_reaper_closes_is_not_reported_as_running_by_a_daemon_that_is_up() {
    let _one = serial();
    let d = a_daemon_with_no_model("harnessd-reaped-child-row");
    let _sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let now = letibot_metrics::now_ms() as i64;
    // The parent is nowhere near its own bound: this close is the child's, not the tree's.
    an_idle_package(&store, ROOT, 10 * 60 * 1000, now);
    let child = format!("{ROOT}-sub-1");
    // Past the 30 minutes `a_child_row` gives a child, with nothing of its own running.
    a_child_row(&store, &child, ROOT, now - 31 * 60 * 1000);
    a_spawn_row(&store, &child, ROOT, d.registry.instance(), "running", None);
    let _hub = a_child_hub(&d, &child, ROOT);

    let acts = letibot_harnessd::reap_pass::pass(&store, Some(&d.registry), "daemon test");

    assert_eq!(
        store.owner(&child).unwrap().unwrap().state,
        letibot_tokencore::store::OwnerState::Closed,
        "the pass never closed the idle child session, so this says nothing about its row: {acts:?}"
    );
    let row = store
        .subagent_run(&child)
        .unwrap()
        .expect("the row is where the spawn left it");
    assert_ne!(
        row.state, "running",
        "the reaper closed a child session and left its own row saying `running`: {acts:?}"
    );
    assert_eq!(row.stopped_by.as_deref(), Some("daemon:close"), "{row:?}");
    // Asked of THIS daemon with its heartbeat up: a `running` row is what makes the census and the
    // resume refuse a session that is closed.
    if let Some(why) = resume_refusal(&row, d.registry.instance(), true) {
        panic!("a resume refused the row the reaper settled: {why}");
    }
    d.registry.close();
}

/// A stop that already names who made it is not the daemon's to rewrite: the close of a session a
/// person stopped leaves `person` in the column, and the refusal with it. The second child is what
/// makes the assertion bite - the same close settles its `running` row, so a close that reached no
/// row at all would leave both causes alone.
#[test]
fn a_child_session_a_person_stopped_keeps_its_final_cause() {
    let _one = serial();
    let mut d = a_daemon_with_no_model("harnessd-person-cause");
    d.cfg.child_park_after = Some(Duration::from_millis(5));
    let mut sessions = Sessions::open_first(&d.parts, d.cfg.clone(), d.registry.clone())
        .expect("the daemon opens");
    let store_path = d.cfg.store.clone().expect("a store");
    let store = letibot_tokencore::store::Store::open(&store_path).expect("a second reader");
    let now = letibot_metrics::now_ms() as i64;
    let stopped = format!("{ROOT}-sub-1");
    let running = format!("{ROOT}-sub-2");
    for id in [&stopped, &running] {
        a_child_row(&store, id, ROOT, now);
        let _hub = a_child_hub(&d, id, ROOT);
        sessions.open(id).expect("the worker opens its child");
    }
    a_spawn_row(
        &store,
        &stopped,
        ROOT,
        d.registry.instance(),
        "killed",
        Some("person"),
    );
    a_spawn_row(
        &store,
        &running,
        ROOT,
        d.registry.instance(),
        "running",
        None,
    );

    park_the_idle_children(&mut sessions, &d.registry, &[&stopped, &running]);

    let kept = store
        .subagent_run(&stopped)
        .unwrap()
        .expect("the row is where the person's stop left it");
    assert_eq!(kept.state, "killed", "{kept:?}");
    assert_eq!(
        kept.stopped_by.as_deref(),
        Some("person"),
        "the daemon's own close rewrote a person's stop"
    );
    let why = resume_refusal(&kept, "another-daemon", true)
        .expect("a person's stop is final at the resume door");
    assert!(why.contains("stopped by a person"), "{why}");

    let settled = store
        .subagent_run(&running)
        .unwrap()
        .expect("the row is where the spawn left it");
    assert_eq!(
        settled.stopped_by.as_deref(),
        Some("daemon:close"),
        "the same close that left a person's cause alone settled nothing at all"
    );
    d.registry.close();
}
