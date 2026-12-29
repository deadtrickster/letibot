//! `GET /v1/sessions/{model}/status` → `progress`: what the running turn is doing, for a chat's
//! wait line (`letibot_bridge::head_api::progress`).
//!
//! One row per phase, read off a real daemon. The fold's own events are published on the session's
//! hub exactly as the harness publishes them, so the phases a provider cannot be scripted into (a
//! seat wait, a door's queue, a prefill frame, a running call) are still the real wire's; and a
//! turn held by the scripted provider on a gate - one text delta, then silence - is the long turn
//! a second and third prompt queue behind.

#[path = "support/golden.rs"]
#[allow(dead_code)]
mod golden;
#[path = "support/world_scripted.rs"]
mod world;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use golden::Volatile;
use letibot_bridge::head_api;
use letibot_sessionlog::event::{DeltaTarget, PromptProgress, SessionEvent};
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::now_ms;
use letibot_tokencore::store::Store;
use letibot_transcript::ToolOutcome;
use serde_json::{Value, json};
use world::{Gate, Script, World};

/// Env is process-global; the tests in this file run one at a time.
static ENV: Mutex<()> = Mutex::new(());

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    static ROOM: std::sync::Once = std::sync::Once::new();
    ROOM.call_once(room_for_descriptors);
    ENV.lock().unwrap_or_else(|e| e.into_inner())
}

/// Each test's server thread serves until the process ends, holding its store and sockets, so a
/// full run passes the usual soft limit of 1024 descriptors. Raise it towards the hard limit.
fn room_for_descriptors() {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls only read and write this local `rlimit`.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) == 0 && lim.rlim_cur < 8192 {
            lim.rlim_cur = lim.rlim_max.min(8192);
            if libc::setrlimit(libc::RLIMIT_NOFILE, &lim) != 0 {
                eprintln!("head_api_progress: the open-file limit stays at its soft value");
            }
        }
    }
}

const HOST: &str = "testbox";
const TOKEN_A: &str = "tok-alice-not-a-real-one";
const TOKENS: &str = "alice tok-alice-not-a-real-one 2026-12-21 owner\n";
const PATH_CHAT: &str = "/v1/chat/completions";

fn chmod600(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let _ = path;
}

fn tokens_path(world: &World) -> std::path::PathBuf {
    let path = world.dir.path().join("tokens");
    if !path.exists() {
        std::fs::write(&path, TOKENS).unwrap();
        chmod600(&path);
    }
    path
}

fn server(world: &World) -> head_api::Server {
    let _ = letibot_bridge::exe_stamp::refuse_if_replaced();
    head_api::Server::new(
        head_api::read_tokens(&tokens_path(world)).expect("one owner token"),
        world.store_path.clone(),
        world.rundir.clone(),
        HOST.into(),
    )
}

fn serve(world: &World, server: Arc<head_api::Server>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    let stop = server.clone();
    world.on_drop(move || stop.stop(addr));
    std::thread::spawn(move || head_api::serve(listener, server));
    addr
}

/// The same, notifying `stub`: the only door that starts the watch head, which is what folds a
/// turn's events while no chat is following it.
fn start_server_notifying(world: &World, stub: &NotifyStub) -> SocketAddr {
    let server = server(world).with_notify(
        head_api::Notifier::new(&stub.url, "notify-secret-not-a-real-one")
            .expect("a notify url")
            .with_backoff(Duration::from_millis(20)),
    );
    serve(world, Arc::new(server))
}

/// The LibreChat side's stub: answers every notify POST with 200 and records nothing, since no
/// test here reads a push.
struct NotifyStub {
    url: String,
}

impl NotifyStub {
    fn start() -> NotifyStub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                read_http(&mut stream);
                let payload = r#"{"ok":true}"#;
                let answer = format!(
                    "HTTP/1.1 200 X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.flush();
            }
        });
        NotifyStub {
            url: format!("http://127.0.0.1:{port}/api/letibot/notify"),
        }
    }
}

/// One request off the socket, headers and body, so the poster's write lands before the answer.
fn read_http(s: &mut TcpStream) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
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
            let head = String::from_utf8_lossy(&acc[..at]).into_owned();
            want = Some(
                head.lines()
                    .find_map(|l| {
                        let (n, v) = l.split_once(':')?;
                        n.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0)
                    + at
                    + 4,
            );
        }
        if want.is_some_and(|want| acc.len() >= want) || acc.len() > (1 << 20) {
            break;
        }
    }
}

fn expose(world: &World) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        if Store::open(&world.store_path)
            .ok()
            .and_then(|s| s.session(&world.session).ok().flatten())
            .is_some()
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon never wrote the session row to its store"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    Store::open(&world.store_path)
        .expect("the store")
        .set_remote_control(&world.session, true)
        .expect("expose the session");
}

fn model_id(world: &World) -> String {
    format!(
        "{}@{HOST}",
        letibot_sessionlog::registry::short_id(&world.session)
    )
}

fn request(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> TcpStream {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer \
         {TOKEN_A}\r\n"
    );
    if let Some(b) = body {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).expect("write head");
    if let Some(b) = body {
        s.write_all(b.as_bytes()).expect("write body");
    }
    s.flush().expect("flush");
    s
}

fn call(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
    read_all(request(addr, method, path, body))
}

fn read_all(mut s: TcpStream) -> (u16, String) {
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read answer");
    let text = String::from_utf8(raw).expect("utf-8");
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or(("", &text));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

/// `GET /v1/sessions/{model}/status` as the owner.
fn status(addr: SocketAddr, model: &str) -> Value {
    let (code, body) = call(addr, "GET", &format!("/v1/sessions/{model}/status"), None);
    assert_eq!(code, 200, "{body}");
    serde_json::from_str(&body).expect("status json")
}

/// Poll the status route until `progress` is a row `of` takes, and return it: a chat polls once a
/// second, a test every 25 ms, for the same reason - the row moves with the turn.
fn wait_progress(addr: SocketAddr, model: &str, what: &str, of: impl Fn(&Value) -> bool) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut seen: Vec<String> = Vec::new();
    loop {
        let v = status(addr, model);
        if of(&v["progress"]) {
            return v["progress"].clone();
        }
        let row = v["progress"].to_string();
        if !seen.contains(&row) {
            seen.push(row);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the status row never said {what}; it said {seen:?}; the last read was {v}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn watch_attached(world: &World) -> bool {
    world
        .registry
        .get(&world.session)
        .map(|h| {
            h.snapshot()
                .heads
                .iter()
                .any(|p| p.identity == head_api::WATCH_IDENTITY)
        })
        .unwrap_or(false)
}

/// The daemon's own hub for the session: what the harness publishes on.
fn hub(world: &World) -> Arc<Hub> {
    world
        .registry
        .get(&world.session)
        .expect("the daemon holds the session")
}

/// A chat completion body, on the default lane.
fn chat_body(model: &str, text: &str) -> String {
    json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": text }],
    })
    .to_string()
}

/// The stream of one chat message, left open for the test to read when the turn is over.
fn chat_stream(addr: SocketAddr, model: &str, text: &str) -> TcpStream {
    request(addr, "POST", PATH_CHAT, Some(&chat_body(model, text)))
}

fn streamed_content(body: &str) -> String {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|chunk| {
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_string)
        })
        .collect()
}

/// A turn the test holds: the door sends one text delta, `first`, then says nothing until `gate`
/// opens - the long turn a chat queues behind. The script after it is what the queued prompts get.
fn held_turn(gate: &Gate, first: &str, after: &[&str]) -> Vec<Script> {
    let mut script = vec![Script::HoldAfterFirst {
        first: first.into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"answer"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    script.extend(after.iter().map(|text| Script::Text((*text).into())));
    script
}

/// One phase's row, pinned as the contract a chat's wait line reads: the row alone, with its
/// clock masked, since the rest of the status body is the chip bar's and has its own goldens.
fn assert_row(world: &World, name: &str, row: &Value) {
    let text = format!(
        "{}\n",
        golden::normalise(
            &row.to_string(),
            &Volatile {
                session: world.session.clone(),
                title: String::new(),
                workspace: world.worktree(),
            },
        )
    );
    golden::assert_golden(name, &text);
}

/// The events the harness publishes, in the shapes it publishes them.
mod said {
    use super::*;

    pub fn round_opens(turn: &str) -> SessionEvent {
        round_of(turn, now_ms())
    }

    /// A round of a turn that began at `began_ms`, which every round of it carries.
    pub fn round_of(turn: &str, began_ms: u64) -> SessionEvent {
        SessionEvent::TurnStarted {
            turn_id: turn.into(),
            model: "mia/mia-1".into(),
            ledger_head: "ab".into(),
            began_ms: Some(began_ms),
        }
    }

    pub fn row_lands(item_id: &str) -> SessionEvent {
        SessionEvent::TranscriptAppended {
            item_id: item_id.into(),
            kind: "tool_result".into(),
            ledger_head: String::new(),
            item: None,
            body_bytes: 0,
        }
    }

    pub fn seat_wait() -> SessionEvent {
        SessionEvent::warning("model_seat_wait", "waiting for a seat on `mia` (4/4 busy)")
    }

    pub fn sent() -> SessionEvent {
        SessionEvent::FirstByte {
            model: "mia/mia-1".into(),
            host: "lab2x1".into(),
            tokens: 211_993,
            cold: true,
            attempt: 1,
            of: 1,
            deadline_ms: None,
        }
    }

    pub fn door_queue(queued: u64) -> SessionEvent {
        SessionEvent::DoorQueue {
            host: "lab2x1".into(),
            queued,
            place: None,
        }
    }

    /// The door's own place for this request, with the estimate of the wait it carries: its queued
    /// comment, or the answer to its `GET /sched/eta`.
    pub fn door_place(position: u64, depth: u64, eta_ms: Option<u64>) -> SessionEvent {
        SessionEvent::DoorQueue {
            host: "lab2x1".into(),
            queued: position,
            place: Some(letibot_sessionlog::DoorPlace::Queued {
                position,
                depth: Some(depth),
                eta_ms,
            }),
        }
    }

    /// The operator's own frame: a 32k prompt, 2k of it cached, estimated by the daemon.
    pub fn prefill_frame(processed: u64) -> SessionEvent {
        SessionEvent::PromptProgress {
            turn_id: "t-progress".into(),
            progress: PromptProgress {
                total: 32_768,
                cache: 2_048,
                processed,
                time_ms: 6_200,
                estimated: true,
            },
        }
    }

    pub fn delta(target: DeltaTarget, text: &str) -> SessionEvent {
        SessionEvent::Delta {
            turn_id: "t-progress".into(),
            target,
            text: text.into(),
        }
    }

    pub fn call_starts(call_id: &str, name: &str) -> SessionEvent {
        SessionEvent::ToolStarted {
            turn_id: "t-progress".into(),
            call_id: call_id.into(),
            name: name.into(),
            access: "exec".into(),
            holds: None,
        }
    }

    pub fn call_ends(call_id: &str) -> SessionEvent {
        SessionEvent::ToolFinished {
            turn_id: "t-progress".into(),
            call_id: call_id.into(),
            outcome: ToolOutcome::Ok,
            payload_digest: "d".into(),
            inline_bytes: 12,
            full_bytes: 12,
            spill: None,
            repairs: 0,
            edits: Vec::new(),
        }
    }

    pub fn round_ends(turn: &str, ends_turn: bool) -> SessionEvent {
        SessionEvent::TurnFinished {
            turn_id: turn.into(),
            finish_reason: letibot_sessionlog::event::FinishReason::Eos,
            usage: Default::default(),
            timings: Default::default(),
            ends_turn,
            prefix_check: None,
            dialect_template_sha: String::new(),
        }
    }

    pub fn turn_ends(turn: &str) -> SessionEvent {
        SessionEvent::TurnEnded {
            turn_id: turn.into(),
        }
    }
}

/// Every phase the fold names, from the events the harness publishes for one turn, folded by the
/// watch head while no chat follows: the round opens, a seat is waited for, the send lands in the
/// door's own queue, a frame that moves is the prefill, the first delta names the channel, a call
/// runs, and the turn's ending takes the row down.
#[test]
fn the_turns_events_name_each_phase_in_turn() {
    let _env = lock_env();
    let world = World::start("progfold", vec![Script::Text("unused".into())]);
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(&world, &stub);
    let model = model_id(&world);
    wait_until("the watch head attaches", || watch_attached(&world));
    let hub = hub(&world);

    assert!(
        status(addr, &model)["progress"].is_null(),
        "no turn, no row"
    );
    hub.publish(said::round_opens("t-progress"));
    let p = wait_progress(addr, &model, "the round is opening", |p| {
        p["phase"] == "prefill"
    });
    assert!(
        p.get("prefill").is_none(),
        "nothing has come back, so there is no frame: {p}"
    );

    hub.publish(said::seat_wait());
    let p = wait_progress(addr, &model, "the seat wait", |p| p["phase"] == "seat");
    assert_row(&world, "progress-seat.json", &p);

    // The seat freed and the round went out - into a router holding requests for a slot.
    let seat_since = p["since_ms"].as_u64().unwrap_or_default();
    hub.publish(said::sent());
    hub.publish(said::door_queue(3));
    let queued = wait_progress(addr, &model, "the door's queue", |p| {
        p["phase"] == "seat" && p["since_ms"].as_u64().unwrap_or_default() > seat_since
    });
    assert!(
        queued.get("prefill").is_none(),
        "a door holding the request is a seat wait, with no frame: {queued}"
    );

    // A frame that moves outranks the queue, and is the row as it came.
    hub.publish(said::prefill_frame(14_336));
    let p = wait_progress(addr, &model, "the prefill", |p| p["phase"] == "prefill");
    assert_row(&world, "progress-prefill.json", &p);

    hub.publish(said::delta(DeltaTarget::Reasoning, "the plan is"));
    let p = wait_progress(addr, &model, "reasoning", |p| p["phase"] == "thinking");
    assert_row(&world, "progress-thinking.json", &p);

    // R523: the round's first byte ended the prefill, so a late frame is not the row again.
    hub.publish(said::prefill_frame(30_000));
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        status(addr, &model)["progress"]["phase"],
        "thinking",
        "a frame after the first byte changes nothing"
    );

    hub.publish(said::delta(DeltaTarget::Text, "done"));
    let p = wait_progress(addr, &model, "the answer", |p| p["phase"] == "writing");
    assert_row(&world, "progress-writing.json", &p);

    hub.publish(said::round_ends("t-progress", false));
    hub.publish(said::call_starts("c-1", "bash"));
    let p = wait_progress(addr, &model, "the call", |p| p["phase"] == "tool");
    assert_row(&world, "progress-tool.json", &p);

    // The call landed: the next round goes out, and this turn's ending takes the row down.
    hub.publish(said::call_ends("c-1"));
    wait_progress(addr, &model, "the next round going out", |p| {
        p["phase"] == "prefill"
    });
    hub.publish(said::round_ends("t-progress", true));
    hub.publish(said::turn_ends("t-progress"));
    wait_progress(addr, &model, "the turn over", |p| p.is_null());
}

/// A prompt queued behind a running turn is the row - the prompts ahead of it, the running turn
/// counted - until its own turn opens; the latest prompt to join the queue is the one the row
/// speaks for, and its place moves as the prompts ahead of it are taken. No watch head here: the
/// completions' own folds are what the status row reads.
#[test]
fn a_queued_prompt_is_the_row_until_its_turn_opens() {
    let _env = lock_env();
    let first_gate = Gate::new();
    let second_gate = Gate::new();
    // Two held turns, then a short one: the second prompt's turn is held too, so the third's
    // place behind it is on the row long enough to read.
    let mut script = held_turn(&first_gate, "half an ", &[]);
    script.extend(held_turn(&second_gate, "second ", &["third-turn-answer"]));
    let world = World::start("progqueue", script);
    expose(&world);
    let addr = serve(&world, Arc::new(server(&world)));
    let model = model_id(&world);

    let first = chat_stream(addr, &model, "open a long turn");
    wait_progress(addr, &model, "the running turn writing", |p| {
        p["phase"] == "writing"
    });

    let second = chat_stream(addr, &model, "QUEUE-MARKER two");
    let p = wait_progress(
        addr,
        &model,
        "the second prompt queued behind the turn",
        |p| p["phase"] == "queued" && p["ahead"] == 1,
    );
    assert_row(&world, "progress-queued.json", &p);

    let third = chat_stream(addr, &model, "QUEUE-MARKER three");
    wait_progress(addr, &model, "the third prompt two behind", |p| {
        p["phase"] == "queued" && p["ahead"] == 2
    });

    // The first turn ends: the second's turn opens, held in its turn, and its claim is over; the
    // third's place is one ahead now, and the row still speaks for the prompt that waits.
    first_gate.release();
    let (code, body) = read_all(first);
    assert_eq!(code, 200, "{body}");
    assert!(streamed_content(&body).contains("half an answer"), "{body}");
    wait_progress(addr, &model, "the third prompt one behind", |p| {
        p["phase"] == "queued" && p["ahead"] == 1
    });
    second_gate.release();
    let (code, body) = read_all(second);
    assert_eq!(code, 200, "{body}");
    assert!(streamed_content(&body).contains("second answer"), "{body}");
    let (code, body) = read_all(third);
    assert_eq!(code, 200, "{body}");
    assert!(
        streamed_content(&body).contains("third-turn-answer"),
        "{body}"
    );
    wait_progress(addr, &model, "every turn over and no claim left", |p| {
        p.is_null()
    });
}

/// A stream that ends while its prompt is still queued - here on the first-token deadline, with
/// the turn ahead of it still held - takes its claim with it: the row is the running turn's
/// again, not a wait nobody is in.
#[test]
fn a_stream_that_ends_while_its_prompt_is_queued_takes_its_claim_with_it() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "progclaim",
        held_turn(&gate, "half an ", &["second-turn-answer"]),
    );
    expose(&world);
    // A first-token deadline the held turn outlasts: the queued stream gives up first.
    let addr = serve(
        &world,
        Arc::new(server(&world).with_first_token(Duration::from_secs(3))),
    );
    let model = model_id(&world);

    let first = chat_stream(addr, &model, "open a long turn");
    wait_progress(addr, &model, "the running turn writing", |p| {
        p["phase"] == "writing"
    });
    let second = chat_stream(addr, &model, "QUEUE-MARKER never");
    wait_progress(addr, &model, "the second prompt queued", |p| {
        p["phase"] == "queued"
    });

    let (code, body) = read_all(second);
    assert_eq!(code, 200, "{body}");
    assert!(
        body.contains("completion_no_reply") && body.contains("has not started a turn"),
        "the queued stream ended on its deadline: {body}"
    );
    wait_progress(addr, &model, "the claim gone with its stream", |p| {
        p["phase"] == "writing"
    });
    gate.release();
    let (code, body) = read_all(first);
    assert_eq!(code, 200, "{body}");
    assert!(streamed_content(&body).contains("half an answer"), "{body}");
    wait_progress(addr, &model, "the turn over", |p| p.is_null());
}

/// With no head on the session, the row is read off the status read's own snapshot: what the
/// daemon's view holds of the turn - the running call, the frame - with a clock only where the
/// view stamped the phase itself. Each read takes the newer snapshot.
#[test]
fn a_turn_no_head_saw_is_read_off_the_snapshot() {
    let _env = lock_env();
    let world = World::start("progsnap", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = serve(&world, Arc::new(server(&world)));
    let model = model_id(&world);
    let hub = hub(&world);

    assert!(
        status(addr, &model)["progress"].is_null(),
        "no turn, no row"
    );
    hub.publish(said::round_opens("t-progress"));
    hub.publish(said::prefill_frame(7_168));
    let p = wait_progress(addr, &model, "the prefill off the snapshot", |p| {
        p["phase"] == "prefill" && p["prefill"]["processed"] == 7_168
    });
    assert!(
        p.get("since_ms").is_none(),
        "a snapshot does not say when the prefill began: {p}"
    );

    hub.publish(said::call_starts("c-1", "bash"));
    let p = wait_progress(addr, &model, "the running call off the snapshot", |p| {
        p["phase"] == "tool" && p["tool"]["name"] == "bash"
    });
    assert_eq!(p["tool"]["label"], "Bash", "{p}");

    hub.publish(said::call_ends("c-1"));
    hub.publish(said::round_ends("t-progress", true));
    hub.publish(said::turn_ends("t-progress"));
    wait_progress(addr, &model, "the turn over off the snapshot", |p| {
        p.is_null()
    });
}

/// How long before the test the long turn of the clock tests began.
const TURN_AGE_MS: u64 = 375 * 60_000;

/// A turn hours old, read off the snapshot: the row never carries the turn's start. A call and a
/// seat wait have stamps of their own; a prefill and a streaming channel have none, so no clock.
#[test]
fn a_snapshots_row_never_carries_the_turns_start() {
    let _env = lock_env();
    let world = World::start("progclock", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = serve(&world, Arc::new(server(&world)));
    let model = model_id(&world);
    let hub = hub(&world);
    let test_began = now_ms();
    let turn_began = test_began - TURN_AGE_MS;
    let own_clock = |p: &Value| {
        let since = p["since_ms"].as_u64();
        assert!(since.is_some_and(|at| at >= test_began), "{p}");
    };
    let no_clock = |p: &Value| assert!(p.get("since_ms").is_none(), "{p}");

    hub.publish(said::round_of("t-progress", turn_began));
    no_clock(&wait_progress(addr, &model, "the round opening", |p| {
        p["phase"] == "prefill"
    }));

    hub.publish(said::seat_wait());
    own_clock(&wait_progress(addr, &model, "the seat wait", |p| {
        p["phase"] == "seat"
    }));

    // A frame proves the send, so the seat wait before it is over.
    hub.publish(said::prefill_frame(0));
    no_clock(&wait_progress(addr, &model, "the prefill", |p| {
        p["phase"] == "prefill" && p["prefill"]["processed"] == 0
    }));

    hub.publish(said::delta(DeltaTarget::Reasoning, "the plan is"));
    no_clock(&wait_progress(addr, &model, "reasoning", |p| {
        p["phase"] == "thinking"
    }));
    hub.publish(said::delta(DeltaTarget::Text, "done"));
    no_clock(&wait_progress(addr, &model, "the answer", |p| {
        p["phase"] == "writing"
    }));

    hub.publish(said::call_starts("c-1", "bash"));
    own_clock(&wait_progress(addr, &model, "the call", |p| {
        p["phase"] == "tool"
    }));
    hub.publish(said::call_ends("c-1"));

    // The next round of the same turn: the first round's seat wait is not this round's.
    std::thread::sleep(Duration::from_millis(5));
    hub.publish(said::row_lands("row-1"));
    hub.publish(said::round_of("t-progress-2", turn_began));
    let p = wait_progress(addr, &model, "the next round opening", |p| {
        p["phase"] != "tool" && p["phase"] != "writing"
    });
    assert_eq!(p["phase"], "prefill", "{p}");
    no_clock(&p);

    hub.publish(said::round_ends("t-progress-2", true));
    hub.publish(said::turn_ends("t-progress-2"));
    wait_progress(addr, &model, "the turn over", |p| p.is_null());
}

/// The same turn, folded live: every phase is clocked from the event that began it, and a prefill
/// that waited in the door's queue does not count the queue.
#[test]
fn the_live_row_is_clocked_from_its_own_phase() {
    let _env = lock_env();
    let world = World::start("progliveclock", vec![Script::Text("unused".into())]);
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(&world, &stub);
    let model = model_id(&world);
    wait_until("the watch head attaches", || watch_attached(&world));
    let hub = hub(&world);
    let test_began = now_ms();
    let since = |p: &Value| p["since_ms"].as_u64().unwrap_or_default();

    hub.publish(said::round_of("t-progress", test_began - TURN_AGE_MS));
    let p = wait_progress(addr, &model, "the round opening", |p| {
        p["phase"] == "prefill"
    });
    assert!(since(&p) >= test_began, "{p}");

    hub.publish(said::sent());
    std::thread::sleep(Duration::from_millis(5));
    let queue_began = now_ms();
    hub.publish(said::door_queue(3));
    let p = wait_progress(addr, &model, "the door's queue", |p| p["phase"] == "seat");
    assert!(since(&p) >= queue_began, "the wait began at the queue: {p}");

    std::thread::sleep(Duration::from_millis(5));
    let prefill_began = now_ms();
    hub.publish(said::prefill_frame(14_336));
    let p = wait_progress(addr, &model, "the prefill", |p| p["phase"] == "prefill");
    assert!(
        since(&p) >= prefill_began,
        "the queue is not the prefill: {p}"
    );

    hub.publish(said::round_ends("t-progress", true));
    hub.publish(said::turn_ends("t-progress"));
    wait_progress(addr, &model, "the turn over", |p| p.is_null());
}

/// The seat row carries the door's estimate of the wait as `eta_ms`, an additive key: a door that
/// says no estimate leaves it out, and a door whose number moves moves the row.
#[test]
fn the_seat_row_carries_the_doors_estimate_of_the_wait() {
    let _env = lock_env();
    let world = World::start("progeta", vec![Script::Text("unused".into())]);
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(&world, &stub);
    let model = model_id(&world);
    wait_until("the watch head attaches", || watch_attached(&world));
    let hub = hub(&world);
    let test_began = now_ms();

    hub.publish(said::round_of("t-progress", test_began));
    hub.publish(said::sent());
    // A depth with no place carries no estimate, and the key is simply not there.
    hub.publish(said::door_queue(3));
    let p = wait_progress(addr, &model, "the door's queue", |p| p["phase"] == "seat");
    assert!(p.get("eta_ms").is_none(), "nothing was invented: {p}");
    hub.publish(said::door_place(3, 9, Some(100_000)));
    let p = wait_progress(addr, &model, "the door's estimate", |p| {
        p["phase"] == "seat" && p["eta_ms"] == 100_000
    });
    hub.publish(said::door_place(2, 9, Some(45_000)));
    let p = wait_progress(addr, &model, "the estimate moving", |p| {
        p["phase"] == "seat" && p["eta_ms"] == 45_000
    });
    assert_eq!(p["phase"], "seat", "{p}");

    hub.publish(said::round_ends("t-progress", true));
    hub.publish(said::turn_ends("t-progress"));
    wait_progress(addr, &model, "the turn over", |p| p.is_null());
}

/// A held stream is `writing` from its first delta, folded by the watch head while it holds, and
/// the row is gone when the turn ends.
#[test]
fn a_held_stream_is_writing_from_its_first_delta() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start("progheld", held_turn(&gate, "half an ", &[]));
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(&world, &stub);
    let model = model_id(&world);
    wait_until("the watch head attaches", || watch_attached(&world));

    let stream = chat_stream(addr, &model, "answer slowly");
    let p = wait_progress(addr, &model, "the held stream writing", |p| {
        p["phase"] == "writing"
    });
    assert!(p["since_ms"].as_u64().unwrap_or_default() > 0, "{p}");
    assert!(
        p.get("prefill").is_none() && p.get("tool").is_none(),
        "the channel is the whole row: {p}"
    );
    gate.release();
    let (code, body) = read_all(stream);
    assert_eq!(code, 200, "{body}");
    assert!(streamed_content(&body).contains("half an answer"), "{body}");
    wait_progress(addr, &model, "the turn over", |p| p.is_null());
}
