//! A model server that restarts under a round: whatever the round was doing when the server went,
//! and whoever opened the turn, the round is asked again on the same door and the turn answers.
//! No turn fails, nobody types `/retry`, and what streamed before the cut is kept nowhere.

use super::*;
use crate::turn_tail::{Bare, Door as TurnDoor, run_turn};
use std::io::Write as _;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const ASK: &str = "MARKER-ASK say hello";
const ANSWER: &str = "THE-SERVER-CAME-BACK";
/// What the server had said when it went. It belongs to no row.
const HALF: &str = "HALF-AN-ANSWER";

/// Where in a round the server goes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cut {
    /// It is not there when the round is sent.
    Refused,
    /// It took the request and closed before a response head.
    BeforeHead,
    /// It held the request in its queue.
    Queued,
    /// It sent a response head and no token.
    Opened,
    /// It was generating.
    MidStream,
    /// It was in the middle of one SSE line.
    MidLine,
    /// It answered that it is shutting down (halo, 09:51).
    ShuttingDown,
    /// The same, inside a stream that had opened.
    ShuttingDownInBand,
    /// The router in front stays up and answers `502` until its backend is back (lu1, 07:37).
    BadGateway,
}

const CUTS: [Cut; 9] = [
    Cut::Refused,
    Cut::BeforeHead,
    Cut::Queued,
    Cut::Opened,
    Cut::MidStream,
    Cut::MidLine,
    Cut::ShuttingDown,
    Cut::ShuttingDownInBand,
    Cut::BadGateway,
];

/// One loopback model server that goes away at `cut` and is back on its port after `down`.
struct Server {
    port: u16,
    /// Rounds carrying [`ASK`] that reached it.
    asked: Arc<AtomicUsize>,
    /// Summary turns that reached it, counted apart from the rounds: the fold is the call the turn
    /// makes for itself, and a test of its rule counts those and nothing else.
    summaries: Arc<AtomicUsize>,
    /// Starts the clock of a server that is away from the first.
    begin: std::sync::mpsc::Sender<()>,
}

impl Server {
    /// The turn starts now: a session that was slow to open must not eat the outage.
    fn begin(&self) {
        let _ = self.begin.send(());
    }

    /// How many summary turns reached it, cut or answered.
    fn summary_asks(&self) -> usize {
        self.summaries.load(Ordering::SeqCst)
    }
}

/// Longer than the ladder of [`config`], so only the door's own rule outlasts it.
const DOWN: Duration = Duration::from_secs(2);

fn reply(s: &mut TcpStream, status: &str, kind: &str, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

fn answers(s: &mut TcpStream) {
    answers_with(s, ANSWER);
}

/// What a summary turn is answered with: the sections are what makes it a record.
const RECORD: &str = "## Objective\\n- outlive a restart\\n## Work State\\n- the fold landed\\n";

fn answers_with(s: &mut TcpStream, text: &str) {
    let body = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
         data: [DONE]\n\n"
    );
    reply(s, "200 OK", "text/event-stream", &body);
}

/// The request line and the body, or `None` for a connection that said nothing (a port check).
fn read_request(s: &mut TcpStream) -> Option<(String, String)> {
    use std::io::Read as _;
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut got: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        if let Some(at) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..at]).into_owned();
            let want: usize = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse().ok())
                .unwrap_or(0);
            if got.len() >= at + 4 + want {
                let line = head.lines().next().unwrap_or_default().to_string();
                return Some((line, String::from_utf8_lossy(&got[at + 4..]).into_owned()));
            }
        }
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Ok(0) | Err(_) => return None,
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
}

fn bad_gateway(s: &mut TcpStream) {
    reply(
        s,
        "502 Bad Gateway",
        "text/plain",
        "http://192.168.1.82:18091: error sending request",
    );
}

const STREAM: &str =
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";

/// Go away the way `cut` says, on a connection that has sent its whole request.
fn cut_it(s: &mut TcpStream, cut: Cut) {
    let half = format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{HALF}\"}}}}]}}\n\n");
    let going = "{\"error\":{\"code\":503,\"message\":\"server is shutting down\",\
                 \"type\":\"unavailable_error\"}}";
    let said = match cut {
        Cut::Refused | Cut::BeforeHead => String::new(),
        Cut::Queued => "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                        X-Llama-Queue-Position: 19\r\nX-Llama-Queue-Depth: 19\r\n\
                        Connection: close\r\n\r\n: queued 14/19\n\n"
            .to_string(),
        Cut::Opened => STREAM.to_string(),
        Cut::MidStream => format!("{STREAM}{half}{half}"),
        Cut::MidLine => format!("{STREAM}{half}data: {{\"choices\":[{{\"del"),
        Cut::ShuttingDownInBand => format!("{STREAM}{half}data: {going}\n\n"),
        Cut::ShuttingDown => {
            return reply(s, "503 Service Unavailable", "application/json", going);
        }
        Cut::BadGateway => {
            return bad_gateway(s);
        }
    };
    let _ = s.write_all(said.as_bytes());
    let _ = s.flush();
    // Let what was said be read as said: the cut comes after it.
    std::thread::sleep(Duration::from_millis(100));
}

/// How many ports these fake doors walk through, and where they start: under the ephemeral range
/// (`ip_local_port_range`), so the kernel never hands one of these numbers to another process.
const PORT_SPAN: u16 = 2_048;

/// Where the band starts. A box without the file (macOS) is taken at the Linux default: its
/// allocator starts higher still, at 49152.
fn port_base() -> u16 {
    let low = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|w| w.parse::<u16>().ok())
        })
        .unwrap_or(32_768);
    low.saturating_sub(PORT_SPAN + 1).max(1_024)
}

/// How long a door that is away waits for its own port back before it calls that a failure. A box
/// still holding the number is a run killed mid-outage, and that clears by itself.
const REBIND_WAIT: Duration = Duration::from_secs(10);

/// Where this process starts its sweep of the band. A door holds its port for the life of the test,
/// so every process on the box works through the same pool; starting them at different points keeps
/// one that starts late from walking over a number another let go a moment ago.
fn sweep_start() -> u32 {
    std::process::id() % PORT_SPAN as u32
}

/// A port for one fake door, bound here and owned by that door for its whole life.
///
/// Not `bind(0)`: a door that goes away hands its number back to the ephemeral pool, and on a box
/// running other checks at once something kept it there - the recorded red is `the port rebinds:
/// AddrInUse` on the door thread, after which the cut never reaches the door (`0 sends, not 1`).
/// Below the pool the number is never handed to anybody, so the door comes back where the session
/// was pointed. The bind here is what says the number is free, and the socket is handed over rather
/// than dropped so nothing takes it in the gap between asking and serving.
fn reserved_door() -> (u16, TcpListener) {
    static NEXT: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);
    let low = port_base();
    let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
    let mut at = next.unwrap_or_else(sweep_start);
    let mut last = None;
    for _ in 0..PORT_SPAN {
        let port = low + (at % PORT_SPAN as u32) as u16;
        at += 1;
        *next = Some(at);
        match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => return (port, l),
            Err(e) => last = Some(e),
        }
    }
    panic!("no free port in {low}..{}: {last:?}", low + PORT_SPAN);
}

/// A server that goes away `times` times, `down` each.
fn server(cut: Cut, times: usize, down: Duration) -> Server {
    let (port, bound) = reserved_door();
    let mut listener = Some(bound);
    let asked = Arc::new(AtomicUsize::new(0));
    let seen = asked.clone();
    let summaries = Arc::new(AtomicUsize::new(0));
    let fold = summaries.clone();
    let mut left = times;
    let (begin, begun) = std::sync::mpsc::channel();
    let mut away_until: Option<Instant> = None;
    let mut away_from_the_first = cut == Cut::Refused;
    if cut == Cut::Refused {
        left = 0;
        drop(listener.take());
    }
    std::thread::spawn(move || {
        loop {
            let up = match listener.take() {
                Some(l) => l,
                None => {
                    if std::mem::take(&mut away_from_the_first) {
                        let _ = begun.recv();
                    }
                    std::thread::sleep(down);
                    // The port is one the kernel never hands out, so this is the same door's own
                    // number come back; whoever holds it is another listener, and that is what the
                    // wait is for.
                    let until = Instant::now() + REBIND_WAIT;
                    loop {
                        match TcpListener::bind(("127.0.0.1", port)) {
                            Ok(l) => break l,
                            Err(_) if Instant::now() < until => {
                                std::thread::sleep(Duration::from_millis(25));
                            }
                            Err(e) => panic!("the port {port} rebinds: {e}"),
                        }
                    }
                }
            };
            for s in up.incoming() {
                let Ok(mut s) = s else { continue };
                let Some((line, body)) = read_request(&mut s) else {
                    continue;
                };
                if away_until.is_some_and(|t| Instant::now() < t) {
                    bad_gateway(&mut s);
                    continue;
                }
                if line.starts_with("GET /health") || line.starts_with("GET /props") {
                    reply(&mut s, "200 OK", "application/json", "{}");
                } else if line.starts_with("GET ") {
                    reply(&mut s, "404 Not Found", "application/json", "{}");
                } else if !body.contains("MARKER-ASK") {
                    answers(&mut s);
                } else {
                    seen.fetch_add(1, Ordering::SeqCst);
                    let record = body.contains("Write the record in exactly these sections");
                    if record {
                        fold.fetch_add(1, Ordering::SeqCst);
                    }
                    if left == 0 {
                        match record {
                            true => answers_with(&mut s, RECORD),
                            false => answers(&mut s),
                        }
                        continue;
                    }
                    left -= 1;
                    cut_it(&mut s, cut);
                    if cut == Cut::BadGateway {
                        let back = Instant::now() + down;
                        away_until = Some(back);
                        continue;
                    }
                    break;
                }
            }
            // Away: the listener goes here, and the port with it. The number is one the kernel never
            // hands out, so the outage still refuses the round, and the rebind above waits out
            // anyone who took the number in the meantime.
            drop(up);
        }
    });
    Server {
        port,
        asked,
        summaries,
        begin,
    }
}

fn own_box(tag: &str, port: u16) -> OwnBox {
    OwnBox::reading(
        tag,
        &format!(
            "[provider.halo]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\nmodel = \"m\"\n\
             window = 131072\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    )
}

fn config(own: &OwnBox, id: &str) -> Config {
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.session_id = id.into();
    cfg.web_search = None;
    cfg.auto_compact = false;
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    // One retry and no long waits: only the door's own rule can carry a round past a restart.
    cfg.http_retries = 1;
    cfg.endpoint_waits = Vec::new();
    cfg.fallback = Vec::new();
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "halo".into(),
        model: Some("m".into()),
        api_key: Some("sk-test".into()),
        thinking: false,
    });
    at_always_ask(&mut cfg);
    cfg
}

fn open(cfg: Config) -> Harness {
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let hub = Hub::new(&cfg.session_id);
    Harness::open(&parts, cfg, hub).expect("the session opens")
}

fn count(h: &Harness, code: &str) -> usize {
    h.hub
        .retained()
        .iter()
        .filter(|e| matches!(&e.event, SessionEvent::Warning { code: c, .. } if c == code))
        .count()
}

fn failed(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::TurnFailed { error, .. } => Some(error.clone()),
            _ => None,
        })
        .collect()
}

/// Whether any row the conversation keeps carries `text`.
fn kept(h: &Harness, text: &str) -> bool {
    h.items().iter().any(|i| format!("{i:?}").contains(text))
}

/// One kind of turn over every cut: what is wrong, one line per cell.
fn over_every_cut(kind: &str, turn: impl Fn(&mut Harness) -> Option<Result<Reply, HarnessError>>) {
    let wrong: Vec<String> = CUTS
        .into_iter()
        .flat_map(|cut| one_cell(kind, cut, &turn))
        .collect();
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

fn one_cell(
    kind: &str,
    cut: Cut,
    turn: &impl Fn(&mut Harness) -> Option<Result<Reply, HarnessError>>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    let srv = server(cut, 1, DOWN);
    let own = own_box(&format!("restart-{kind}-{cut:?}"), srv.port);
    let mut h = open(config(&own, &format!("s-{kind}-{cut:?}")));
    srv.begin();
    let began = Instant::now();
    let out = turn(&mut h);
    let took = began.elapsed();
    let mut say = |what: String| wrong.push(format!("{kind} x {cut:?}: {what}"));
    match &out {
        Some(Ok(r)) if r.text.contains(ANSWER) => {}
        other => say(format!("no answer: {other:?}")),
    }
    if let Some(e) = failed(&h.hub).first() {
        say(format!("a failed turn: {e}"));
    }
    let sends = srv.asked.load(Ordering::SeqCst);
    let want = if cut == Cut::Refused { 1 } else { 2 };
    if sends != want {
        say(format!("{sends} sends, not {want}"));
    }
    if kept(&h, HALF) {
        say("the half answer is a row".into());
    }
    let waits = count(&h, "self_door_waiting");
    if waits != 1 {
        say(format!("the wait was said {waits} times"));
    }
    let halved = matches!(cut, Cut::MidStream | Cut::MidLine | Cut::ShuttingDownInBand);
    let discarded = h.hub.retained().iter().any(|e| {
        matches!(&e.event, SessionEvent::Warning { code, detail, .. }
            if code == "self_door_waiting" && detail.contains("is discarded"))
    });
    if discarded != halved {
        say(format!("a discarded partial was said: {discarded}"));
    }
    if took > DOWN + Duration::from_secs(7) {
        say(format!(
            "stalled {took:?} on a server that was gone {DOWN:?}"
        ));
    }
    wrong
}

#[test]
fn a_top_level_turn_outlives_a_restart_at_every_cut() {
    over_every_cut("top", |h| {
        run_turn(h, &mut Bare, TurnDoor::Prompt, |h| {
            h.submit_operator(ASK).map(Some)
        })
    });
}

/// A package's turns are messages from the seat that started it.
#[test]
fn a_package_childs_turn_outlives_a_restart_at_every_cut() {
    over_every_cut("package", |h| {
        run_turn(h, &mut Bare, TurnDoor::Message, |h| {
            h.parents_message_turn("cc-seat", ASK, Vec::new(), None)
                .map(Some)
        })
    });
}

#[test]
fn a_room_woken_turn_outlives_a_restart_at_every_cut() {
    over_every_cut("room", |h| {
        let id = h.cfg.session_id.clone();
        crate::room::wake::push_chat(
            &id,
            7,
            letibot_room::chat::Reach::Dm,
            format!("#7 [dm] from peer@box to you: {ASK}"),
        );
        run_turn(h, &mut Bare, TurnDoor::Wake, |h| h.wake())
    });
}

/// A schedule's run is an agent's prompt that no person is attached to.
#[test]
fn a_scheduled_prompt_outlives_a_restart_at_every_cut() {
    over_every_cut("scheduled", |h| {
        run_turn(h, &mut Bare, TurnDoor::Prompt, |h| {
            h.submit_with_context_from(ASK, &[], None, &Voice::Agent, Vec::new())
                .map(Some)
        })
    });
}

/// An in-process subagent (`task`), on a thread of its own: its parent reads an answer.
#[test]
fn a_subagent_outlives_a_restart_at_every_cut() {
    let mut wrong = Vec::new();
    for cut in CUTS {
        let srv = server(cut, 1, DOWN);
        let own = own_box(&format!("restart-task-{cut:?}"), srv.port);
        srv.begin();
        let (status, _) = a_child(&own, &format!("s-parent-{cut:?}"), |_| {});
        if !matches!(&status, TaskStatus::Done { answer, .. } if answer.contains(ANSWER)) {
            wrong.push(format!("task x {cut:?}: {status:?}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

use letibot_tools::builtins::task::{Placement, TaskRunner as _, TaskSpec, TaskStatus};

/// One child run to its settlement, and its own hub's failed turns.
fn a_child(
    own: &OwnBox,
    parent: &str,
    shape: impl FnOnce(&mut Config),
) -> (TaskStatus, Vec<String>) {
    let mut base = config(own, parent);
    shape(&mut base);
    let parts = Parts::load(&base).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create_under(parent, "the parent", Default::default(), None)
        .expect("the parent's hub");
    let runner = crate::harness::children::HarnessTaskRunner::for_enqueue(
        &parts,
        base,
        registry.clone(),
        Vec::new(),
    );
    *runner.local_window.lock().unwrap() = Some(Some(32_768));
    let spec = TaskSpec {
        placement: Placement::Host,
        placement_asked: true,
        model: Some("halo/m".into()),
        ..TaskSpec::default()
    };
    let handle = runner.start(ASK, &spec).expect("the child starts");
    let slot = runner
        .slots
        .lock()
        .unwrap()
        .iter()
        .find(|(h, _)| h == &handle)
        .map(|(_, s)| s.clone())
        .expect("a slot for the child");
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut failures = Vec::new();
    loop {
        if let Some(hub) = registry.get(&handle) {
            failures = failed(&hub);
        }
        if let Some(status) = slot.settled_status() {
            return (status, failures);
        }
        assert!(
            Instant::now() < deadline,
            "the child did not settle: {:?}",
            slot.status()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Serve the session's own clock the way the daemon's idle pass does, until `done`.
fn idle_until(h: &mut Harness, done: impl Fn(&Harness) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done(h) {
        assert!(Instant::now() < deadline, "the session never resumed");
        if h.limit_due() {
            h.resume_due_limits_with(|h, notice| {
                run_turn(h, &mut Bare, TurnDoor::Limit, |h| {
                    h.resume_after_limit(notice).map(Some)
                })
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Down past the bound: the turn ends with one message, is not a failure, and is taken up by the
/// session itself once the server is back.
#[test]
fn a_server_down_past_the_bound_parks_the_turn_and_the_session_resumes_it() {
    let srv = server(Cut::Refused, 0, Duration::from_secs(5));
    let own = own_box("restart-bound", srv.port);
    let mut cfg = config(&own, "s-bound");
    cfg.self_door_restart_budget = Duration::from_secs(2);
    let mut h = open(cfg);
    srv.begin();
    let out = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.submit_operator(ASK).map(Some)
    })
    .expect("a turn runs");
    let said = match out {
        Err(HarnessError::LimitParked { said }) => said,
        other => panic!("the turn is parked, not ended: {other:?}"),
    };
    assert!(
        said.contains(&format!("127.0.0.1:{}", srv.port)) && said.contains("by itself"),
        "{said}"
    );
    assert!(!said.contains("/retry"), "nobody has to type it: {said}");
    assert_eq!(count(&h, "self_door_down"), 1);
    assert_eq!(count(&h, "turn_failed"), 0);
    let rows = h.items().len();
    idle_until(&mut h, |h| kept(h, ANSWER));
    assert_eq!(failed(&h.hub), Vec::<String>::new());
    assert_eq!(h.items().len(), rows + 1, "only the answer was added");
    assert!(h.limit_park().is_none() && !h.has_failed_turn());
    assert_eq!(count(&h, "self_door_back"), 1);
}

/// The same past the bound for a child: its parent sees it running, then answered.
#[test]
fn a_subagent_whose_server_is_down_past_the_bound_still_answers() {
    let srv = server(Cut::MidStream, 1, Duration::from_secs(5));
    let own = own_box("restart-bound-task", srv.port);
    let (status, failures) = a_child(&own, "s-bound-parent", |c| {
        c.self_door_restart_budget = Duration::from_secs(2);
    });
    assert!(
        matches!(&status, TaskStatus::Done { answer, .. } if answer.contains(ANSWER)),
        "{status:?}"
    );
    assert_eq!(failures, Vec::<String>::new());
}

/// A daemon that stops while a turn is parked on a server: the next one still owes it.
#[test]
fn a_park_on_a_server_outlives_the_daemon() {
    let srv = server(Cut::Refused, 0, Duration::from_secs(5));
    let own = own_box("restart-daemon", srv.port);
    let mut cfg = config(&own, "s-daemon");
    cfg.self_door_restart_budget = Duration::from_secs(1);
    let mut h = open(cfg.clone());
    srv.begin();
    let _ = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.submit_operator(ASK).map(Some)
    });
    assert!(h.limit_park().is_some());
    drop(h);
    let mut h = open(cfg);
    h.restore_limit_state();
    assert!(h.limit_park().is_some(), "the next daemon owes the turn");
    idle_until(&mut h, |h| kept(h, ANSWER));
}

/// A prompt typed while the turn is parked waits with it: one model call answers both.
#[test]
fn a_prompt_to_a_parked_session_waits_and_is_answered_when_the_server_is_back() {
    let srv = server(Cut::Refused, 0, Duration::from_secs(6));
    let own = own_box("restart-prompt", srv.port);
    let mut cfg = config(&own, "s-prompt");
    cfg.self_door_restart_budget = Duration::from_secs(1);
    let mut h = open(cfg);
    srv.begin();
    let _ = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.submit_operator(ASK).map(Some)
    });
    let second = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.ask_a_park_now();
        h.submit_operator("MARKER-ASK and another").map(Some)
    })
    .expect("a turn runs");
    assert!(
        matches!(second, Err(HarnessError::LimitParked { .. })),
        "{second:?}"
    );
    idle_until(&mut h, |h| kept(h, ANSWER));
    assert_eq!(srv.asked.load(Ordering::SeqCst), 1);
    assert_eq!(failed(&h.hub), Vec::<String>::new());
}

/// Two restarts under one round (lu3 at 09:51, lu1 at 09:53).
#[test]
fn a_round_cut_twice_is_asked_a_third_time() {
    let srv = server(Cut::MidStream, 2, Duration::from_millis(700));
    let own = own_box("restart-twice", srv.port);
    let mut h = open(config(&own, "s-twice"));
    let out = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.submit_operator(ASK).map(Some)
    })
    .expect("a turn runs");
    assert!(matches!(&out, Ok(r) if r.text.contains(ANSWER)), "{out:?}");
    assert_eq!(srv.asked.load(Ordering::SeqCst), 3);
    assert_eq!(count(&h, "self_door_waiting"), 1, "one outage, one row");
}

/// Six restarts of a pool of boxes under ONE round (s-1798471882691964717, 2026-12-28: seven
/// cuts in 80 minutes, each one a server restart, a router drain or a box stop). Every cut is the
/// door's and none of them is a count to run out of: the round goes out again after each, and the
/// turn answers.
#[test]
fn a_round_cut_seven_times_is_sent_an_eighth_time_and_answers() {
    let srv = server(Cut::MidStream, 7, Duration::from_millis(300));
    let own = own_box("restart-seven", srv.port);
    let mut h = open(config(&own, "s-seven"));
    let out = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.submit_operator(ASK).map(Some)
    })
    .expect("a turn runs");
    assert!(
        matches!(&out, Ok(r) if r.text.contains(ANSWER)),
        "seven cuts ended the turn: {out:?}"
    );
    assert_eq!(
        srv.asked.load(Ordering::SeqCst),
        8,
        "seven cuts, eight sends"
    );
    assert_eq!(count(&h, "self_door_waiting"), 1, "one outage, one row");
    assert_eq!(failed(&h.hub), Vec::<String>::new());
}

/// A door that cuts this prompt every time is not cut for ever either: what stops the resends is
/// the restart window, and the end of that window is a PARK the session takes up again, never a
/// failed turn.
#[test]
fn a_prompt_the_server_dies_on_every_time_is_parked_past_the_window_and_not_failed() {
    let srv = server(Cut::MidStream, usize::MAX, Duration::from_millis(50));
    let own = own_box("restart-poison", srv.port);
    let mut cfg = config(&own, "s-poison");
    cfg.self_door_restart_budget = Duration::from_secs(5);
    let mut h = open(cfg);
    let out = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
        h.submit_operator(ASK).map(Some)
    })
    .expect("a turn runs");
    assert!(
        matches!(out, Err(HarnessError::LimitParked { .. })),
        "{out:?}"
    );
    assert!(
        h.limit_park().is_some(),
        "a window spent on our own door parks the turn; it does not fail it"
    );
    assert_eq!(count(&h, "turn_failed"), 0);
    // One send per second of the window: the four the old bound stopped at, and more.
    assert!(
        srv.asked.load(Ordering::SeqCst) > 4,
        "a count of cuts, not the window, ended the turn"
    );
}

/// Claude Code's own server: a turn that ended on the API being away goes on by itself.
#[test]
fn a_claude_turn_the_api_dropped_goes_on_by_itself() {
    for (n, ending) in [
        r#""api_error_type":"overloaded_error","api_error_status":529,"result":"API Error: 529 Overloaded""#,
        r#""api_error_type":"api_error","api_error_status":502,"result":"API Error: 502 Bad Gateway""#,
        r#""result":"API Error: Connection error.""#,
    ]
    .into_iter()
    .enumerate()
    {
        let (own, bin) = super::claude_children::a_box_with_claude(&format!("claude-restart-{n}"));
        std::fs::write(
            bin.join("play"),
            format!(
                "{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"@SID@\",\"model\":\"claude-fake\"}}\n\
                 {{\"type\":\"assistant\",\"message\":{{\"model\":\"<synthetic>\",\"id\":\"msg_api\",\
                 \"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\
                 \"text\":\"API Error\"}}]}},\"parent_tool_use_id\":null,\"session_id\":\"@SID@\"}}\n\
                 {{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,{ending},\"session_id\":\"@SID@\"}}\n"
            ),
        )
        .expect("the stream to play");
        let mut cfg = Config::for_this_box(own.workspace());
        cfg.mode = letibot_tools::mode::Mode::ALLOW_ALL_HERE;
        cfg.session_id = format!("s-claude-restart-{n}");
        cfg.store = Some(own.workspace().join("sessions.db"));
        cfg.notes_home = Some(own.notes().to_path_buf());
        cfg.providers_file = Some(own.providers().to_path_buf());
        cfg.web_search = None;
        cfg.engine = crate::claude_engine::Engine::Claude;
        cfg.self_door_restart_budget = Duration::from_secs(2);
        let mut h = open(cfg);
        let out = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
            h.submit_operator("FAKE-PLAY").map(Some)
        })
        .expect("a turn runs");
        assert!(
            matches!(out, Err(HarnessError::LimitParked { .. })),
            "{ending}: {out:?}"
        );
        assert_eq!(failed(&h.hub), Vec::<String>::new());
        idle_until(&mut h, |h| kept(h, "FAKE-CLAUDE-ANSWER"));
        assert!(h.limit_park().is_none());
    }
}

/// darwin after its restart: the server that comes back holds no state for the delta chain and
/// says `resend_full` inside a 200 stream. The full body goes once, at once, and the turn answers.
#[test]
fn a_restart_that_lost_the_delta_state_is_sent_the_full_body_once() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let log: Arc<std::sync::Mutex<Vec<&'static str>>> = Default::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        // A router: its port stays open while the backend behind it restarts.
        let mut restarted = false;
        for s in listener.incoming() {
            let Ok(mut s) = s else { continue };
            let Some((line, body)) = read_request(&mut s) else {
                continue;
            };
            if line.starts_with("GET ") {
                let on = "{\"delta_turns\":{\"enabled\":true}}";
                reply(&mut s, "200 OK", "application/json", on);
                continue;
            }
            let delta = body.contains("previous_response_id");
            seen.lock().unwrap().push(match (delta, restarted) {
                (true, false) => "delta, cut",
                (true, true) => "delta, missed",
                (false, _) => "full",
            });
            let said = if delta && !std::mem::replace(&mut restarted, true) {
                format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{HALF}\"}}}}]}}\n\n")
            } else if delta {
                "data: {\"error\":{\"code\":\"resend_full\",\"type\":\"delta_miss\",\
                     \"reason\":\"unknown_id\",\"message\":\"no state for chatcmpl-1 on this \
                     server\"}}\n\n"
                    .to_string()
            } else {
                format!(
                    "data: {{\"id\":\"chatcmpl-1\",\"choices\":[{{\"delta\":{{\"content\":\
                         \"{ANSWER}\"}},\"finish_reason\":\"stop\"}}],\
                         \"delta_state\":{{\"response_id\":\"chatcmpl-1\",\"tier\":\"slot\"}}}}\n\n\
                         data: [DONE]\n\n"
                )
            };
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     X-Llama-Queue-Position: 6\r\nX-Llama-Queue-Depth: 6\r\n\
                     Connection: close\r\n\r\n: queued 6/6\n\n: seated\n\n{said}"
            );
            let _ = s.flush();
        }
    });
    let own = OwnBox::reading(
        "restart-delta",
        &format!(
            "[provider.halo]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\nmodel = \"m\"\n\
             window = 131072\nhosting = \"self\"\ndelta_turns = true\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\n"
        ),
    );
    let mut h = open(config(&own, "s-delta"));
    for ask in [ASK, "and once more"] {
        let out = run_turn(&mut h, &mut Bare, TurnDoor::Prompt, |h| {
            h.submit_operator(ask).map(Some)
        })
        .expect("a turn runs");
        assert!(matches!(&out, Ok(r) if r.text.contains(ANSWER)), "{out:?}");
    }
    assert_eq!(
        *log.lock().unwrap(),
        ["full", "delta, cut", "delta, missed", "full"]
    );
    assert_eq!(failed(&h.hub), Vec::<String>::new());
}

/// A conversation big enough that `compact` has to ask the door for a record of it.
fn history_to_fold(h: &mut Harness) {
    for n in 0..6 {
        h.record_notice(&format!("{ASK} {n} {}", "x ".repeat(40_000)))
            .expect("a history row");
    }
}

/// A compaction's summary is a call of its own, outside the turn loop: it waits its server out too.
#[test]
fn a_summary_whose_server_restarted_is_asked_again_and_the_fold_lands() {
    for cut in [Cut::MidStream, Cut::BadGateway] {
        let srv = server(cut, 1, DOWN);
        let own = own_box(&format!("restart-fold-{cut:?}"), srv.port);
        let mut cfg = config(&own, &format!("s-fold-{cut:?}"));
        cfg.context_window = Some(1_000_000);
        let mut h = open(cfg);
        history_to_fold(&mut h);
        let out = h.compact();
        assert!(
            out.is_ok(),
            "{cut:?}: {:?}",
            out.err().map(|e| e.to_string())
        );
        assert_eq!(count(&h, "self_door_waiting"), 1, "{cut:?}");
        assert_eq!(count(&h, "self_door_back"), 1, "{cut:?}");
        assert!(!kept(&h, HALF), "{cut:?}");
    }
}

/// The pool drain of [`a_round_cut_seven_times_is_sent_an_eighth_time_and_answers`], on the call
/// the turn makes for itself: seven restarts under one summary. It used to stop at four resends
/// and fail the fold, which is a session losing its whole transcript's record to the door. The
/// rule is the round's now: a cut is sent again however often it comes, and the restart window is
/// the only bound.
#[test]
fn a_summary_cut_seven_times_is_asked_an_eighth_and_the_fold_lands() {
    const CUTS: usize = 7;
    let srv = server(Cut::MidStream, CUTS, Duration::from_millis(200));
    let own = own_box("restart-fold-seven", srv.port);
    let mut cfg = config(&own, "s-fold-seven");
    cfg.context_window = Some(1_000_000);
    let mut h = open(cfg);
    history_to_fold(&mut h);
    let out = h.compact();
    let asked = srv.summary_asks();
    assert!(
        out.is_ok(),
        "seven cuts of the summary failed the fold after {asked} send(s): {:?}",
        out.err().map(|e| e.to_string())
    );
    // Seven cuts need eight sends; the bound this replaces stopped at four resends.
    assert!(
        asked > CUTS,
        "the summary was sent {asked} time(s); seven cuts need eight sends"
    );
    assert_eq!(failed(&h.hub), Vec::<String>::new());
    assert!(!kept(&h, HALF), "what a cut sent is kept nowhere");
}

/// The door is UP: its health route answers the whole time while the request is lost mid-answer,
/// which is a router in front of a pool dropping one connection. A round is resent for that; a
/// summary was not — its wait only began once the door stopped answering its probe, so the cut
/// that costs a round nothing ended a fold.
#[test]
fn a_summary_cut_by_a_door_that_stays_up_is_resent_and_the_fold_lands() {
    const CUTS: usize = 6;
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let fold = Arc::new(AtomicUsize::new(0));
    let seen = fold.clone();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let Ok(mut s) = s else { continue };
            let Some((line, body)) = read_request(&mut s) else {
                continue;
            };
            if line.starts_with("GET ") {
                reply(&mut s, "200 OK", "application/json", "{}");
            } else if body.contains("Write the record in exactly these sections")
                && seen.fetch_add(1, Ordering::SeqCst) < CUTS
            {
                let half =
                    format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"{HALF}\"}}}}]}}\n\n");
                let _ = s.write_all(format!("{STREAM}{half}").as_bytes());
                let _ = s.flush();
                // Let the delta be read as said, then close: no finish_reason, no [DONE]. The
                // connection is dropped and the listener stays up, answering every probe.
                std::thread::sleep(Duration::from_millis(50));
            } else {
                answers_with(&mut s, RECORD);
            }
        }
    });
    let own = own_box("restart-fold-up", port);
    let mut cfg = config(&own, "s-fold-up");
    cfg.context_window = Some(1_000_000);
    let mut h = open(cfg);
    history_to_fold(&mut h);
    let out = h.compact();
    let asked = fold.load(Ordering::SeqCst);
    assert!(
        out.is_ok(),
        "a door that was up the whole time failed the fold after {asked} send(s): {:?}",
        out.err().map(|e| e.to_string())
    );
    assert!(asked > CUTS, "the summary was sent {asked} time(s)");
    assert_eq!(failed(&h.hub), Vec::<String>::new());
}

/// `--prompt` has no worker loop behind it: the run serves its own park, and answers.
#[test]
fn a_one_shot_whose_server_is_down_past_the_bound_still_answers() {
    let srv = server(Cut::Refused, 0, Duration::from_secs(4));
    let own = own_box("restart-oneshot", srv.port);
    let mut cfg = config(&own, "s-oneshot");
    cfg.self_door_restart_budget = Duration::from_secs(2);
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(
            "s-oneshot".to_string(),
            "",
            crate::sessions::Sessions::wiring(&cfg),
        )
        .expect("the session");
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry.clone())
        .expect("the run opens it");
    srv.begin();
    let out = sessions.submit_operator("s-oneshot", ASK);
    assert!(
        matches!(out, Err(HarnessError::LimitParked { .. })),
        "{out:?}"
    );
    let deadline = Some(Instant::now() + Duration::from_secs(20));
    let reply = sessions
        .wait_out_a_down_server("s-oneshot", deadline)
        .expect("the run answers");
    assert!(reply.text.contains(ANSWER), "{reply:?}");
    assert!(
        sessions
            .wait_out_a_down_server("s-oneshot", deadline)
            .is_none(),
        "nothing is parked any more"
    );
}
