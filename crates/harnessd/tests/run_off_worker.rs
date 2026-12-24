//! The operator's `!` run does not hold the daemon's worker - the proof, plus the two
//! behaviours the handoff has to keep.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use letibot_harnessd::config::{Config, Seat};
use letibot_harnessd::{Daemon, Dialect, Parts, Sessions};
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::event::{SessionEvent, TodoBy, TodoEntry, TodoStatus};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_sessionlog::registry::Registry;
use letibot_transcript::{CallOrigin, Speaker, TranscriptItem, UserPart};
use letibot_turn::Endpoint;

mod support;

/// How long the in-flight run sleeps. Long enough that a probe submitted about a second in is still
/// mid-flight on any box; short enough that the old shape's failure path - the probe served only
/// after the run - stays inside the driver's deadline with room for a slow open.
const RUN_SLEEP: u64 = 6;

/// The probe row's content - how a driver tells ITS `TodosUpdated` from any other.
const PROBE: &str = "bang-worker-probe-row";

fn repo() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("the workspace root is two levels above this crate")
        .to_path_buf()
}

fn config(session: &str, socket: &std::path::Path, model_port: u16) -> Config {
    let mut cfg = Config::for_this_box(repo());
    // Not this box's configuration, and not this box's model
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = Dialect::Qwen;
    // The `vocab_gguf` gate at each test says this box HAS a vocabulary; this is the one it
    // was talking about. `Config::for_this_box` carries no default - a daemon on the byte
    // vocabulary needs none - so a harness built here must be handed one.
    cfg.vocab_gguf = support::vocab::gguf();
    cfg.session_id = session.into();
    cfg.socket = socket.to_path_buf();
    cfg.endpoint = Endpoint::new("127.0.0.1", model_port);
    // A seat that can run commands: unconfined (`leticode`), `bash` seated, and a mode that needs
    // no oracle - the point here is the exec path, not the mode.
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    cfg
}

fn parts(cfg: &Config) -> Parts {
    let p = Parts::load(cfg).expect(
        "the vocabulary must load; set LETIBOT_VOCAB_GGUF if this box is not the one \
         this repository is developed on",
    );
    // The operator's per-project mode is not this test's business.
    *p.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    p
}

fn socket_path(tag: &str) -> std::path::PathBuf {
    letibot_sessionlog::testing::scratch(&format!("letibot-bang-worker-{tag}"))
        .with_extension("sock")
}

/// A model server that refuses in the one way the retry rule respects.
fn refusing_model_stub() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            // Read until the headers end and the body the headers name has arrived, so the client's
            // write side is finished before the answer arrives.
            let mut acc: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                match s.read(&mut buf) {
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Ok(0) | Err(_) => break,
                    Ok(n) => acc.extend_from_slice(&buf[..n]),
                }
                if let Some(head_end) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
                    let body_have = acc.len() - (head_end + 4);
                    let body_want = acc[..head_end]
                        .split(|b| *b == b'\n')
                        .find_map(|line| {
                            let line = String::from_utf8_lossy(line);
                            let (name, value) = line.split_once(':')?;
                            name.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    if body_have >= body_want {
                        break;
                    }
                }
                if acc.len() > (1 << 20) {
                    break;
                }
            }
            let _ = s.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    port
}

/// A daemon, a seated head, and the handles a driver needs. The threads are in their real
/// places
struct Setup {
    daemon: Daemon,
    client: HeadClient,
    rx: Receiver<Inbound>,
    hub: Arc<letibot_sessionlog::hub::Hub>,
    registry: Arc<Registry>,
}

fn setup(tag: &str, session: &str) -> (Setup, Config) {
    let model_port = refusing_model_stub();
    let socket = socket_path(tag);
    let cfg = config(session, &socket, model_port);
    let registry = Registry::new();
    registry
        .create(session.to_string(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let daemon = Daemon::serve(registry.clone(), &socket).expect("the socket binds");
    let (client, _hello, reader) =
        HeadClient::attach(&socket, session, 0, "tui", "worker-test", Caps::default())
            .expect("a head attaches");
    let (tx, rx) = channel();
    std::thread::spawn(move || pump(reader, tx));
    let hub = registry
        .get(session)
        .expect("the session is in the registry");
    (
        Setup {
            daemon,
            client,
            rx,
            hub,
            registry,
        },
        cfg,
    )
}

fn probe_todo() -> TodoEntry {
    TodoEntry {
        content: PROBE.to_string(),
        status: TodoStatus::Pending,
        by: TodoBy::Operator,
        when: None,
        needs: Vec::new(),
    }
}

/// What one driver has seen, in the order the head saw it.
#[derive(Default)]
struct Record {
    /// The probe's `TodosUpdated` - the fact that the worker was free to serve it.
    todos_seq: Option<u64>,
    /// The run's size note (`operator_shell_ran`) - the settle's first publication.
    note_seq: Option<u64>,
    /// Every `tool_result` row announcement, in seq order.
    tool_rows: Vec<u64>,
    /// How many `tool_result` rows the snapshot held at the moment the probe was served. `None`
    /// until then; `0` is the claim under test.
    tool_rows_at_probe: Option<usize>,
    /// The run's start as the daemon announced it: the seq it was said at, the job and the
    /// command. `None` when no `OperatorShellStarted` arrived.
    started: Option<(u64, String, String)>,
    /// How many rows the snapshot held when the start was announced: the run's own rows land at
    /// its settle, so this is what says the announcement came while it was in flight.
    rows_at_start: Option<usize>,
    /// The warning codes the hub said, in order.
    warned: Vec<String>,
    /// The job's settlement as the head read it: the handle and the state word.
    settled: Option<(String, String)>,
}

/// One event off the head's pump, flattened to what the drivers match on.
enum Seen {
    Todos(u64),
    Note(u64),
    ToolRow(u64),
    Started(u64, String, String),
    Warned(String),
    Settled(String, String),
    Rejected(String),
    Other,
}

fn classify(frame: ServerFrame) -> Seen {
    match frame {
        ServerFrame::Event(env) => match &env.event {
            SessionEvent::TodosUpdated { todos } if todos.iter().any(|t| t.content == PROBE) => {
                Seen::Todos(env.seq)
            }
            SessionEvent::Warning { code, .. } if code == "operator_shell_ran" => {
                Seen::Note(env.seq)
            }
            SessionEvent::Warning { code, .. } => Seen::Warned(code.clone()),
            SessionEvent::TranscriptAppended { kind, .. } if kind == "tool_result" => {
                Seen::ToolRow(env.seq)
            }
            SessionEvent::OperatorShellStarted { job, command } => {
                Seen::Started(env.seq, job.clone(), command.clone())
            }
            SessionEvent::JobSettled { job, state, .. } => {
                Seen::Settled(job.clone(), state.clone())
            }
            _ => Seen::Other,
        },
        ServerFrame::Rejected { reason, .. } => Seen::Rejected(reason),
        _ => Seen::Other,
    }
}

/// Take one frame off the pump and fold it into the record. A refused frame panics: every frame a
/// driver sends is one the test's premise depends on, and a rejection silently awaited would read as
/// a timeout rather than as what it is.
fn fold(hub: &letibot_sessionlog::hub::Hub, rec: &mut Record, inb: Inbound) {
    match classify(Inbound::frame(inb)) {
        Seen::Todos(seq) => {
            if rec.todos_seq.is_none() {
                // The snapshot at the moment the probe was served - the state the worker had
                // produced by then. Taken now, once, because later reads would describe a later
                // world.
                rec.tool_rows_at_probe = Some(
                    hub.snapshot()
                        .items
                        .iter()
                        .filter(|i| i.kind == "tool_result")
                        .count(),
                );
                rec.todos_seq = Some(seq);
            }
        }
        Seen::Note(seq) => {
            rec.note_seq.get_or_insert(seq);
        }
        Seen::ToolRow(seq) => rec.tool_rows.push(seq),
        Seen::Started(seq, job, command) => {
            if rec.started.is_none() {
                rec.rows_at_start = Some(hub.snapshot().items.len());
                rec.started = Some((seq, job, command));
            }
        }
        Seen::Warned(code) => rec.warned.push(code),
        Seen::Settled(job, state) => rec.settled = Some((job, state)),
        Seen::Rejected(reason) => {
            panic!("the daemon refused a frame this test depends on: {reason}")
        }
        Seen::Other => {}
    }
}

/// Pump until `done` or the deadline. The deadline is generous - it exists so a regression reads as
/// its missing fact rather than as a hung test - and every driver asserts on what it actually got.
fn watch(
    rx: &Receiver<Inbound>,
    hub: &letibot_sessionlog::hub::Hub,
    rec: &mut Record,
    done: impl Fn(&Record) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline && !done(rec) {
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(inb) => fold(hub, rec, inb),
            Err(RecvTimeoutError::Timeout) => {}
            Err(e) => panic!("the head's pump died: {e}"),
        }
    }
}

/// While a `!` run is in flight, the worker serves everything else. A `! sleep` is
/// submitted; a second later - while that sleep MUST still be running - the same head
/// submits its todo board, and the test requires 1.
#[test]
fn a_bang_run_in_flight_leaves_the_worker_free() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (setup, cfg) = setup("free", "bang-worker-free");
    let p = parts(&cfg);
    let Setup {
        daemon,
        client,
        rx,
        hub,
        registry,
    } = setup;
    let marker = format!("bang-free-marker-{}", std::process::id());
    let line = format!("! sleep {RUN_SLEEP} && printf bang-ran > {marker} && cat {marker}");
    let mut sessions = Sessions::open_first(&p, cfg, registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        let line = line.clone();
        std::thread::spawn(move || {
            let mut client = client;
            client
                .operator_shell(0, &line)
                .expect("the `!` line is accepted");
            // Not a synchronisation - the run is dispatched within milliseconds, and this only
            // makes sure the probe goes in while it is in flight rather than racing the submit
            // itself.
            std::thread::sleep(Duration::from_millis(900));
            client
                .set_operator_todos(0, vec![probe_todo()], Vec::new())
                .expect("the probe is accepted");
            let mut rec = Record::default();
            watch(&rx, &hub, &mut rec, |rec| {
                rec.todos_seq.is_some() && rec.note_seq.is_some() && !rec.tool_rows.is_empty()
            });
            registry.close();
            rec
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("the driver thread");
    daemon.shutdown();

    // 1. The probe was served first. On the old shape both of these fail: the worker came back
    // from the run with the note and the rows already appended, and only then reached the probe.
    let todos_seq = rec
        .todos_seq
        .expect("the probe's TodosUpdated never arrived");
    let note_seq = rec.note_seq.expect("the run's size note never landed");
    assert!(
        !rec.tool_rows.is_empty(),
        "the run's result row never landed"
    );
    assert!(
        todos_seq < note_seq,
        "the probe was served only after the run's size note — the worker was held \
         by the run: todos at seq {todos_seq}, note at seq {note_seq}"
    );
    assert!(
        todos_seq < rec.tool_rows[0],
        "the probe was served only after the run's result row — the worker was held \
         by the run: todos at seq {todos_seq}, row at seq {}",
        rec.tool_rows[0]
    );

    // 2. And the run had not settled when it was. This is the assertion that names the defect in
    // its own words: nothing else runs WHILE the run is in flight, not merely before it starts.
    assert_eq!(
        rec.tool_rows_at_probe,
        Some(0),
        "a bang row already existed when the probe was served — the run had settled \
         first, which is the defect this file exists against"
    );

    // 3. The run happened anyway, once, in the feature's own shape.
    let snap = hub.snapshot();
    let items: Vec<&TranscriptItem> = snap.items.iter().filter_map(|i| i.item.as_ref()).collect();
    let typed = items
        .iter()
        .filter(|i| match i {
            TranscriptItem::User {
                speaker: Speaker::Operator,
                parts,
            } => parts
                .iter()
                .any(|p| matches!(p, UserPart::Text { text } if text == &line)),
            _ => false,
        })
        .count();
    assert_eq!(
        typed, 1,
        "the typed line must land once, as the operator's own row: {items:?}"
    );
    let results: Vec<&&TranscriptItem> = items
        .iter()
        .filter(|i| matches!(i, TranscriptItem::ToolResult { name, .. } if name == "bash"))
        .collect();
    assert_eq!(
        results.len(),
        1,
        "the run's result must land exactly once: {items:?}"
    );
    let payload_len = match results[0] {
        TranscriptItem::ToolResult {
            call_id,
            outcome,
            payload,
            origin: Some(CallOrigin::Operator { who }),
            ..
        } => {
            assert_eq!(call_id, "bang-1", "the id the worker minted");
            assert_eq!(who, "worker-test", "the head's identity, as the actor");
            assert!(
                matches!(outcome, letibot_transcript::ToolOutcome::Ok),
                "the command ran: {payload}"
            );
            assert!(
                payload.contains("bang-ran"),
                "the row carries the command's output: {payload}"
            );
            payload.len()
        }
        other => panic!("the row after the line is not the command's result: {other:?}"),
    };
    let wrote = std::fs::read_to_string(repo().join(&marker)).unwrap_or_default();
    assert_eq!(
        wrote, "bang-ran",
        "the command ran in the session's workspace"
    );
    let _ = std::fs::remove_file(repo().join(&marker));

    // And the size note names what it put in the conversation - the disclosure is computed from the
    // payload this row carries, so the two must agree.
    let note = hub
        .retained()
        .iter()
        .find_map(|env| match &env.event {
            SessionEvent::Warning { code, detail, .. } if code == "operator_shell_ran" => {
                Some(detail.clone())
            }
            _ => None,
        })
        .expect("the size note is on the log");
    assert!(
        note.contains(&format!("{payload_len} byte(s) of context")),
        "the note must name the payload's size ({payload_len}): {note}"
    );
    assert!(
        note.contains(&format!("sleep {RUN_SLEEP}")),
        "the note names the command as typed minus the bang: {note}"
    );
}

/// A second `!` line typed while one is in flight waits, then runs once. The serialization
/// the one-input-handle rule needs (`Prompts` holds ONE input handle per session so two
/// concurrent runs would steal each other's card and `!send`).
#[test]
fn a_second_bang_line_waits_for_the_run_in_flight_and_runs_once() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (setup, cfg) = setup("serial", "bang-worker-serial");
    let p = parts(&cfg);
    let Setup {
        daemon,
        client,
        rx,
        hub,
        registry,
    } = setup;
    let first = format!("bang-serial-first-{}", std::process::id());
    let second = format!("bang-serial-second-{}", std::process::id());
    let line1 = format!("! sleep 2 && printf first > {first}");
    // The probe is the file check, not a timestamp - mtime granularity would make this a race
    // existence at the moment the second run starts is not.
    let line2 = format!(
        "! if [ -f {first} ]; then printf after-first > {second}; else printf overlapped > {second}; fi"
    );
    let mut sessions = Sessions::open_first(&p, cfg, registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        let line1 = line1.clone();
        let line2 = line2.clone();
        std::thread::spawn(move || {
            let mut client = client;
            client
                .operator_shell(0, &line1)
                .expect("the first `!` line is accepted");
            // Submitted at once, while the first MUST be in flight or still queued - either way ahead
            // of it in the order the operator typed.
            client
                .operator_shell(0, &line2)
                .expect("the second `!` line is accepted");
            let mut rec = Record::default();
            watch(&rx, &hub, &mut rec, |rec| rec.tool_rows.len() >= 2);
            registry.close();
            rec
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("the driver thread");
    daemon.shutdown();

    assert_eq!(
        rec.tool_rows.len(),
        2,
        "both runs' results must land; got {}",
        rec.tool_rows.len()
    );
    // The serialization itself.
    let wrote_first = std::fs::read_to_string(repo().join(&first)).unwrap_or_default();
    assert_eq!(wrote_first, "first", "the first run ran");
    let wrote_second = std::fs::read_to_string(repo().join(&second)).unwrap_or_default();
    assert_eq!(
        wrote_second, "after-first",
        "the second line must see the first run's file — it waited for the run in \
         flight rather than overlapping it"
    );
    let _ = std::fs::remove_file(repo().join(&first));
    let _ = std::fs::remove_file(repo().join(&second));

    // And each ran exactly once, in the order typed.
    let snap = hub.snapshot();
    let items: Vec<&TranscriptItem> = snap.items.iter().filter_map(|i| i.item.as_ref()).collect();
    for (line, n) in [(&line1, "first"), (&line2, "second")] {
        let typed = items
            .iter()
            .filter(|i| match i {
                TranscriptItem::User { parts, .. } => parts
                    .iter()
                    .any(|p| matches!(p, UserPart::Text { text } if text == line)),
                _ => false,
            })
            .count();
        assert_eq!(
            typed, 1,
            "the {n} line must land once as the operator's own row: {items:?}"
        );
    }
    let bangs: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::ToolResult { name, call_id, .. } if name == "bash" => {
                Some(call_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        bangs,
        ["bang-1", "bang-2"],
        "one result per run, minted in submission order, none repeated: {items:?}"
    );
}

/// The head is told the run started - its job and its command - while it is in flight. A head
/// that is told nothing draws the line `queued` until its rows land, which for a two-minute
/// command is two minutes of a row that says nothing is running.
#[test]
fn a_bang_run_is_announced_as_started_while_it_is_in_flight() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (setup, cfg) = setup("started", "bang-worker-started");
    let p = parts(&cfg);
    let Setup {
        daemon,
        client,
        rx,
        hub,
        registry,
    } = setup;
    let command = format!("sleep {RUN_SLEEP}");
    let mut sessions = Sessions::open_first(&p, cfg, registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        let typed = format!("! {command}");
        std::thread::spawn(move || {
            let mut client = client;
            client
                .operator_shell(0, &typed)
                .expect("the `!` line is accepted");
            let mut rec = Record::default();
            watch(&rx, &hub, &mut rec, |rec| {
                rec.started.is_some() && rec.note_seq.is_some() && !rec.tool_rows.is_empty()
            });
            registry.close();
            rec
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let rec = driver.join().expect("the driver thread");
    daemon.shutdown();

    let (seq, job, said) = rec
        .started
        .expect("the daemon never said the run had started");
    assert_eq!(
        said, command,
        "the announcement names the command as typed, bang off: {said:?}"
    );
    assert!(
        !job.is_empty() && job.starts_with('j'),
        "and the job a promote moves, as `job_list` spells it: {job:?}"
    );
    assert_eq!(
        rec.rows_at_start,
        Some(0),
        "the run's rows were already there when it was said to start"
    );
    let note_seq = rec.note_seq.expect("the run's size note never landed");
    assert!(
        seq < note_seq,
        "the start was said at the settle, not before it: start at {seq}, note at {note_seq}"
    );
}

/// Ctrl+O on a `!` run. The head's `Promote` frame reaches the run's own wait loop through the
/// hub's flag, and the run settles as a background job long before the command would have ended.
#[test]
fn a_promote_frame_moves_the_bang_run_to_the_background() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (setup, cfg) = setup("promote", "bang-worker-promote");
    let p = parts(&cfg);
    let Setup {
        daemon,
        client,
        rx,
        hub,
        registry,
    } = setup;
    let command = format!("sleep {RUN_SLEEP}");
    let mut sessions = Sessions::open_first(&p, cfg, registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            let mut client = client;
            client
                .operator_shell(0, &format!("! {command}"))
                .expect("the `!` line is accepted");
            let mut rec = Record::default();
            watch(&rx, &hub, &mut rec, |rec| rec.started.is_some());
            // Exactly the frame `ctrl-o` sends, once the run is known to be in flight.
            let at = rec.started.as_ref().map(|(seq, ..)| *seq).unwrap_or(0);
            client.promote(at).expect("the promote frame is written");
            let took = Instant::now();
            watch(&rx, &hub, &mut rec, |rec| {
                rec.note_seq.is_some() && !rec.tool_rows.is_empty()
            });
            registry.close();
            (rec, took.elapsed())
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let (rec, took) = driver.join().expect("the driver thread");
    daemon.shutdown();

    assert!(
        took < Duration::from_secs(RUN_SLEEP),
        "the run waited the whole command out: {took:?} for a {RUN_SLEEP}s sleep"
    );
    assert!(
        rec.warned.iter().any(|c| c == "promote_in_flight"),
        "the worker never saw the request against the run in flight: {:?}",
        rec.warned
    );
    let snap = hub.snapshot();
    let row = snap
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .find_map(|i| match i {
            TranscriptItem::ToolResult {
                call_id,
                outcome,
                payload,
                ..
            } if call_id == "bang-1" => Some((outcome.clone(), payload.clone())),
            _ => None,
        })
        .expect("the run's result row");
    assert!(
        matches!(row.0, letibot_transcript::ToolOutcome::Backgrounded { ref handle, .. } if !handle.is_empty()),
        "the row says the run moved to the background: {:?}",
        row.0
    );
    assert!(
        row.1.contains("moved this to the background"),
        "in the words the operator reads: {}",
        row.1
    );
}

/// The run's result row by its call id: the outcome and the payload.
fn result_row(
    hub: &letibot_sessionlog::hub::Hub,
    call_id: &str,
) -> (letibot_transcript::ToolOutcome, String) {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .find_map(|i| match i {
            TranscriptItem::ToolResult {
                call_id: at,
                outcome,
                payload,
                ..
            } if at == call_id => Some((outcome.clone(), payload.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the result row `{call_id}`"))
}

/// Whether THIS process has SIGINT ignored (`SigIgn`'s bit for signal 2 in `/proc/self/status`):
/// the premise of the interrupt test below, asserted rather than assumed.
fn sigint_ignored() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                let mask = l.strip_prefix("SigIgn:")?.trim();
                u64::from_str_radix(mask, 16).ok()
            })
        })
        .is_some_and(|mask| mask & 0b10 != 0)
}

/// Esc at a head, on a `! sleep 600`: the `InterruptShell` frame reaches the run's own wait loop,
/// the run ends at once on the interrupt, and its row says it was interrupted and how it ended.
/// The test makes its own process ignore SIGINT and SIGQUIT first - a daemon started under a
/// wrapper or a screen inherits exactly that - so the proof is that the run still takes the
/// interrupt: measured 7 ms end to end, against 2.5 s for the grace and the SIGKILL. Measured
/// 2026-12-03: before the frame, the same Esc said *nothing is running* and the command ran on.
#[test]
fn an_interrupt_frame_stops_the_bang_run_and_its_row_says_how_it_ended() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    // SAFETY: `signal` on two signals of this process, restored at the end; the harness under
    // test runs in this process, so its runs inherit whatever is set here.
    let (had_int, had_quit) = unsafe {
        (
            libc::signal(libc::SIGINT, libc::SIG_IGN),
            libc::signal(libc::SIGQUIT, libc::SIG_IGN),
        )
    };
    assert!(
        sigint_ignored(),
        "the premise: this process now ignores SIGINT, as a wrapped daemon's would"
    );
    let (setup, cfg) = setup("interrupt", "bang-worker-interrupt");
    let p = parts(&cfg);
    let Setup {
        daemon,
        client,
        rx,
        hub,
        registry,
    } = setup;
    let mut sessions = Sessions::open_first(&p, cfg, registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            let mut client = client;
            client
                .operator_shell(0, "! sleep 600")
                .expect("the `!` line is accepted");
            let mut rec = Record::default();
            watch(&rx, &hub, &mut rec, |rec| rec.started.is_some());
            let job = rec
                .started
                .as_ref()
                .map(|(_, job, _)| job.clone())
                .expect("the daemon said the run started");
            // Exactly the frame Esc sends at a head, naming the job it was announced under.
            client
                .interrupt_shell(&job)
                .expect("the interrupt frame is written");
            let took = Instant::now();
            watch(&rx, &hub, &mut rec, |rec| {
                rec.note_seq.is_some() && !rec.tool_rows.is_empty()
            });
            registry.close();
            (rec, job, took.elapsed())
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let (rec, job, took) = driver.join().expect("the driver thread");
    daemon.shutdown();

    assert!(
        took < Duration::from_secs(30),
        "the run was not stopped: {took:?} for a 600s sleep"
    );
    assert!(
        !rec.warned.iter().any(|c| c == "nothing_to_interrupt"),
        "the daemon said there was nothing to stop: {:?}",
        rec.warned
    );
    let row = result_row(&hub, "bang-1");
    assert!(
        matches!(
            &row.0,
            letibot_transcript::ToolOutcome::Failed { reason } if reason.starts_with(&format!("`{job}` was interrupted — "))
        ),
        "the row's outcome says the run was interrupted, and how it ended: {:?}",
        row.0
    );
    assert!(
        row.1
            .contains(&format!("[interrupted] the operator stopped `{job}`")),
        "in the words the operator reads: {}",
        row.1
    );
    // Said under --nocapture: the interrupt ends the run at once although this process ignores
    // SIGINT, because the run's child reset the two dispositions before exec.
    eprintln!("the interrupt ended the run in {took:?}: {:?}", row.0);
    assert!(
        took < Duration::from_secs(1),
        "the run took the grace and the SIGKILL: an ignored SIGINT reached it: {took:?}"
    );
    assert!(
        row.1.contains("ended on signal") || row.1.contains("exited"),
        "and the row says the interrupt ended it: {}",
        row.1
    );
    // SAFETY: the dispositions this process had before the test, put back.
    unsafe {
        libc::signal(libc::SIGINT, had_int);
        libc::signal(libc::SIGQUIT, had_quit);
    }
}

/// ctrl-o, then the jobs pane's `x`: a `!` run moved to the background is a job like any other,
/// `/job kill` ends it, and the head reads its settlement as killed by the operator - not a row
/// left saying `running` for a process that is gone.
#[test]
fn a_promoted_bang_run_is_killed_by_the_job_kill_verb_and_settles_as_killed() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (setup, cfg) = setup("kill", "bang-worker-kill");
    let p = parts(&cfg);
    let Setup {
        daemon,
        client,
        rx,
        hub,
        registry,
    } = setup;
    let mut sessions = Sessions::open_first(&p, cfg, registry.clone()).expect("the session opens");

    let driver = {
        let registry = registry.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            let mut client = client;
            client
                .operator_shell(0, "! sleep 600")
                .expect("the `!` line is accepted");
            let mut rec = Record::default();
            watch(&rx, &hub, &mut rec, |rec| rec.started.is_some());
            let (at, job, _) = rec
                .started
                .clone()
                .expect("the daemon said the run started");
            // ctrl-o: the run moves to the background and its rows land as `Backgrounded`.
            client.promote(at).expect("the promote frame is written");
            watch(&rx, &hub, &mut rec, |rec| {
                rec.note_seq.is_some() && !rec.tool_rows.is_empty()
            });
            // The jobs pane's `x`, exactly as the head sends it.
            client
                .slash(0, &format!("job kill {job}"))
                .expect("the kill is written");
            watch(&rx, &hub, &mut rec, |rec| rec.settled.is_some());
            registry.close();
            (rec, job)
        })
    };

    daemon.run(&mut sessions, |_, _| {});
    let (rec, job) = driver.join().expect("the driver thread");
    daemon.shutdown();

    let row = result_row(&hub, "bang-1");
    assert!(
        matches!(row.0, letibot_transcript::ToolOutcome::Backgrounded { ref handle, .. } if handle == &job),
        "the row says the run moved to the background: {:?}",
        row.0
    );
    let settled = rec
        .settled
        .expect("the job's settlement never reached the head");
    assert_eq!(settled.0, job, "the settlement names the job");
    assert!(
        settled.1.contains("killed by the operator"),
        "and it ended as the operator's kill, not `running`: {}",
        settled.1
    );
    assert!(
        !rec.warned.iter().any(|c| c == "slash_refused"),
        "the kill verb was refused: {:?}",
        rec.warned
    );
}
