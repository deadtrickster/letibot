//! `letibot-mcp head-api` - LibreChat as a head of a letibot session.
//!
//! A real daemon in this process over a scripted fake provider; the head-api server in another
//! thread on loopback. What is asserted: auth, `/v1/models` exposes only `/remote-control on`
//! sessions, one completion sends only the last user message and streams text, reasoning and
//! compact tool lines in order then `[DONE]`, a disconnect leaves the turn running, `/stop` and
//! `POST /v1/sessions/{model}/interrupt` interrupt (the completion following the turn ends on
//! `_Stopped._`), a card streams its numbered options and the next message answers it (both a
//! choice and the `Reply…` free row), `allow_always` is listed with its rule and answered here (an
//! optional `pattern`, else the rule), and `/remote-control` survives a daemon restart. Only the
//! session's OWN card is written into a completion's text, the dock and the push carry it and the
//! board questions relayed here, and head-api's real answers are pinned as goldens under
//! `tests/fixtures/head_api/` - the contract LibreChat's staging mock replays.

#[path = "support/golden.rs"]
mod golden;
#[path = "support/world_scripted.rs"]
mod world;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use golden::{Volatile, assert_golden, normalise, pretty, reply};
use letibot_bridge::head_api;
use letibot_sessionlog::client::{HeadClient, Inbound, pump};
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_tokencore::store::{SessionRecord, Store, TodoBy, TodoItem, TodoNeed, TodoStatus};
use letibot_transcript::{TranscriptItem, UserPart};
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
                eprintln!("head_api: the open-file limit stays at its soft value");
            }
        }
    }
}

const HOST: &str = "testbox";
const TOKEN_A: &str = "tok-alice-not-a-real-one";
const TOKEN_B: &str = "tok-phone-not-a-real-one";

fn start_server(world: &World) -> SocketAddr {
    start_server_patience(world, None)
}

/// The same server with a chosen first-token deadline, so a stuck turn needs no two-minute
/// wait to be observed.
fn start_server_patience(world: &World, first_token: Option<Duration>) -> SocketAddr {
    start_server_with(world, first_token, None)
}

/// The same server, naming a board question's seat through `roster` when it has one: without one
/// a seat is drawn from its id alone, which is what the goldens without a room pin.
fn start_server_with(
    world: &World,
    first_token: Option<Duration>,
    roster: Option<Arc<dyn head_api::SeatRoster>>,
) -> SocketAddr {
    start_server_full(world, first_token, roster, None)
}

/// The same server with the room door aimed at `rooms` - a test coordinator's socket - instead of
/// the box's own. `None` leaves it at the box's coordinator, which no test in this file opens.
fn start_server_full(
    world: &World,
    first_token: Option<Duration>,
    roster: Option<Arc<dyn head_api::SeatRoster>>,
    rooms: Option<std::path::PathBuf>,
) -> SocketAddr {
    start_server_tokens(
        world,
        first_token,
        roster,
        rooms,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
    )
}

/// The two test tokens, the phone's line sharing this world's session.
fn start_server_shared(world: &World) -> SocketAddr {
    start_server_tokens(
        world,
        None,
        None,
        None,
        &format!(
            "alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B} sessions={}\n",
            world.session
        ),
    )
}

/// The same server with the token file written as `text` rather than the two test tokens. A
/// paired token is stored under a label that ALREADY carries the `librechat:` prefix, and only
/// this door lets a test hold one.
fn start_server_tokens(
    world: &World,
    first_token: Option<Duration>,
    roster: Option<Arc<dyn head_api::SeatRoster>>,
    rooms: Option<std::path::PathBuf>,
    text: &str,
) -> SocketAddr {
    start_server_patiences(world, first_token, None, roster, rooms, text, None)
}

/// The same server with a chosen turn deadline, so a turn that outlives its completion
/// stream is observed without sitting out the half hour.
fn start_server_turn(world: &World, turn: Duration) -> SocketAddr {
    start_server_patiences(
        world,
        None,
        Some(turn),
        None,
        None,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
        None,
    )
}

/// The server with the Claude Code answer pinned, so the model listing is the same on a box that
/// runs `claude` and on one that does not: `true` lists the engine's rows, `false` lists none.
/// A test that counts `/v1/models` rows takes this instead of [`start_server`].
fn start_server_engine(world: &World, claude: bool) -> SocketAddr {
    start_server_patiences(
        world,
        None,
        None,
        None,
        None,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
        Some(claude),
    )
}

fn start_server_patiences(
    world: &World,
    first_token: Option<Duration>,
    turn: Option<Duration>,
    roster: Option<Arc<dyn head_api::SeatRoster>>,
    rooms: Option<std::path::PathBuf>,
    text: &str,
    claude: Option<bool>,
) -> SocketAddr {
    // A start or a wake first reads the build stamp out of this process's executable, once per
    // process. A debug test binary is a gigabyte, so it is read here, outside any read timeout.
    let _ = letibot_bridge::exe_stamp::refuse_if_replaced();
    let path = world.dir.path().join("tokens");
    std::fs::write(&path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tokens = head_api::read_tokens(&path).expect("two tokens");
    let server = head_api::Server::new(
        tokens,
        world.store_path.clone(),
        world.rundir.clone(),
        HOST.into(),
    )
    .with_projects_file(Some(world.dir.path().join("projects.toml")));
    let server = match first_token {
        Some(p) => server.with_first_token(p),
        None => server,
    };
    let server = match turn {
        Some(p) => server.with_turn_patience(p),
        None => server,
    };
    let server = match roster {
        Some(r) => server.with_seat_roster(r),
        None => server,
    };
    let server = match rooms {
        Some(p) => server.with_room_socket(p),
        None => server,
    };
    let server = match claude {
        Some(true) => server.with_claude_available(|| true),
        Some(false) => server.with_claude_available(|| false),
        None => server,
    };
    let server = Arc::new(server);
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    let stop = server.clone();
    world.on_drop(move || stop.stop(addr));
    std::thread::spawn(move || head_api::serve(listener, server));
    addr
}

fn expose(world: &World) {
    // The daemon opens the session on its worker thread a moment after the socket binds.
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

fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> TcpStream {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(t) = token {
        head.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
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

fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, String) {
    read_all(request(addr, method, path, token, body))
}

fn read_until(s: &mut TcpStream, needle: &str) -> String {
    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return acc,
            Ok(n) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
        if acc.contains(needle) {
            return acc;
        }
    }
}

fn sse_chunks(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|l| *l != "[DONE]")
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

fn delta_field(chunk: &Value, field: &str) -> Option<String> {
    chunk["choices"][0]["delta"][field]
        .as_str()
        .map(str::to_string)
}

fn streamed_content(chunks: &[Value]) -> String {
    chunks
        .iter()
        .filter_map(|c| delta_field(c, "content"))
        .collect()
}

fn streamed_reasoning(chunks: &[Value]) -> String {
    chunks
        .iter()
        .filter_map(|c| delta_field(c, "reasoning_content"))
        .collect()
}

/// The data of every `event: row` event in a completion stream, in order - the record rows the
/// chunks do not draw.
fn sse_rows(body: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut kind: Option<&str> = None;
    for line in body.lines() {
        if let Some(name) = line.strip_prefix("event: ") {
            kind = Some(name.trim());
        } else if let Some(data) = line.strip_prefix("data: ") {
            if kind == Some("row") {
                rows.push(serde_json::from_str(data).unwrap_or_else(|e| panic!("{e}: {data}")));
            }
            kind = None;
        } else if line.trim().is_empty() {
            kind = None;
        }
    }
    rows
}

/// The JSON body of the first fenced `letibot-<tag>` block in a message.
fn fence_json(body: &str, tag: &str) -> Option<Value> {
    let open = format!("```letibot-{tag}");
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        if line.trim() != open {
            continue;
        }
        let mut json = String::new();
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                return serde_json::from_str(&json).ok();
            }
            json.push_str(inner);
            json.push('\n');
        }
        return None;
    }
    None
}

/// The JSON bodies of every fenced `letibot-<tag>` block in a message, in the order they came.
/// A block whose body is not JSON is not a fence and is left out.
fn fence_jsons(body: &str, tag: &str) -> Vec<Value> {
    let open = format!("```letibot-{tag}");
    let mut out: Vec<Value> = Vec::new();
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        if line.trim() != open {
            continue;
        }
        let mut json = String::new();
        for inner in lines.by_ref() {
            if inner.trim() == "```" {
                if let Ok(v) = serde_json::from_str(&json) {
                    out.push(v);
                }
                break;
            }
            json.push_str(inner);
            json.push('\n');
        }
    }
    out
}

fn chat(addr: SocketAddr, model: &str, text: &str) -> (u16, String) {
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": text }],
        "letibot": { "fences": ["letibot-media"] },
    })
    .to_string();
    call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body))
}

/// A chat as a client that names no fences sends it: a deployed chat older than the newest fence.
fn chat_plain(addr: SocketAddr, model: &str, text: &str) -> (u16, String) {
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": text }],
    })
    .to_string();
    call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body))
}

const PATH_CHAT: &str = "/v1/chat/completions";
const PATH_CARDS: &str = "/v1/cards";
const PATH_CARDS_ANSWER: &str = "/v1/cards/answer";

/// The card dock's list.
fn cards_of(addr: SocketAddr, model: &str) -> (u16, Value) {
    let (status, body) = call(
        addr,
        "GET",
        &format!("{PATH_CARDS}?model={model}"),
        Some(TOKEN_A),
        None,
    );
    (
        status,
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}")),
    )
}

/// Answer one card through the explicit card API.
fn answer_card(addr: SocketAddr, model: &str, req_id: &str, extra: Value) -> (u16, Value) {
    let (status, said) = answer_card_raw(addr, model, req_id, extra);
    (
        status,
        serde_json::from_str(&said).unwrap_or_else(|e| panic!("{e}: {said}")),
    )
}

/// The same, as the bytes answered: the goldens are the real output, not a re-serialisation.
fn answer_card_raw(addr: SocketAddr, model: &str, req_id: &str, extra: Value) -> (u16, String) {
    answer_card_as(addr, TOKEN_A, model, req_id, extra)
}

/// The same answer sent with `token`.
fn answer_card_as(
    addr: SocketAddr,
    token: &str,
    model: &str,
    req_id: &str,
    extra: Value,
) -> (u16, String) {
    let mut body = json!({ "model": model, "req_id": req_id });
    if let Some(obj) = extra.as_object() {
        for (k, v) in obj {
            body[k] = v.clone();
        }
    }
    call(
        addr,
        "POST",
        PATH_CARDS_ANSWER,
        Some(token),
        Some(&body.to_string()),
    )
}

fn assistant_said(world: &World, needle: &str) -> bool {
    world
        .registry
        .get(&world.session)
        .expect("the hub")
        .snapshot()
        .items
        .iter()
        .any(|i| {
            matches!(
                &i.item,
                Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                    if text.contains(needle)
            )
        })
}

fn option_number_for(block: &str, needle: &str) -> Option<usize> {
    block.lines().find_map(|line| {
        if !line.contains(needle) {
            return None;
        }
        line.trim()
            .split_once('.')
            .and_then(|(n, _)| n.trim().parse::<usize>().ok())
    })
}

#[test]
fn wrong_or_missing_token_is_401() {
    let _env = lock_env();
    let dir = std::env::temp_dir().join(format!("head-api-auth-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tokens");
    std::fs::write(&path, format!("alice {TOKEN_A}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tokens = head_api::read_tokens(&path).unwrap();
    let (addr, _serving) = serve_until_dropped(head_api::Server::new(
        tokens,
        dir.join("no-store"),
        dir.join("no-run"),
        HOST.into(),
    ));

    let (status, body) = call(addr, "GET", "/v1/models", None, None);
    assert_eq!(status, 401, "{body}");
    let (status, _) = call(addr, "GET", "/v1/models", Some("wrong-token"), None);
    assert_eq!(status, 401);
    let (status, _) = call(
        addr,
        "POST",
        PATH_CHAT,
        Some("wrong-token"),
        Some(r#"{"model":"x","messages":[]}"#),
    );
    assert_eq!(status, 401);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Discovery and the protocol stamps: `docs/protocol/auth.md` step 1.
// ---------------------------------------------------------------------------

/// A server with no World to stop it: stopped when this drops, so its accept thread and port do
/// not outlive the test.
struct Serving(Arc<head_api::Server>, SocketAddr);

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.stop(self.1);
    }
}

/// Serve `server` on a loopback port until the guard drops.
fn serve_until_dropped(server: head_api::Server) -> (SocketAddr, Serving) {
    let server = Arc::new(server);
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    let serving = Serving(server.clone(), addr);
    std::thread::spawn(move || head_api::serve(listener, server));
    (addr, serving)
}

/// A head-api with tokens and no daemon behind it: discovery and the head bytes are the server's
/// own knowledge, so nothing else is needed to answer them.
fn bare_server(tag: &str) -> (SocketAddr, std::path::PathBuf, Serving) {
    let dir = std::env::temp_dir().join(format!("head-api-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tokens");
    std::fs::write(&path, format!("alice {TOKEN_A}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (addr, serving) = serve_until_dropped(head_api::Server::new(
        head_api::read_tokens(&path).unwrap(),
        dir.join("no-store"),
        dir.join("no-run"),
        HOST.into(),
    ));
    (addr, dir, serving)
}

/// One round trip that keeps the head. `call` and `read_all` drop the headers, and here the head
/// is the thing under test.
fn ask(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (u16, Vec<String>, String) {
    let mut stream = request(addr, method, path, token, None);
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .expect("a read timeout");
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the answer");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let lines: Vec<String> = head.lines().map(str::to_string).collect();
    let status = lines
        .first()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, lines, body.to_string())
}

fn header(lines: &[String], name: &str) -> Option<String> {
    let name = format!("{name}: ");
    lines
        .iter()
        .find(|l| l.starts_with(&name))
        .map(|l| l[name.len()..].to_string())
}

/// The two facts a golden cannot pin: the build this test binary was compiled from, and the
/// ephemeral port the server landed on. Everything else goes through the suite's `normalise`.
fn unpin(text: String, addr: SocketAddr) -> String {
    // None of these answers carries a session, a title or a workspace, so the volatile facts are
    // filled with strings that cannot appear in them: the masking is then a no-op.
    let v = Volatile {
        session: "no-session".into(),
        title: String::new(),
        workspace: String::new(),
    };
    normalise(
        &text
            .replace(letibot_bridge::exe_stamp::mine(), "<build>")
            .replace(&format!("http://{addr}"), "http://<addr>"),
        &v,
    )
}

/// The three discovery routes answer an unauthenticated request (Q13: "only the two well-known
/// routes plus `/v1/info`").
#[test]
fn the_discovery_routes_answer_without_a_token() {
    let _env = lock_env();
    let (addr, dir, _serving) = bare_server("discovery");
    for path in [
        "/v1/info",
        "/.well-known/oauth-protected-resource",
        "/.well-known/oauth-authorization-server",
    ] {
        let (status, head, body) = ask(addr, "GET", path, None);
        assert_eq!(status, 200, "{path}: {body}");
        assert_eq!(header(&head, "X-Letibot-Protocol").as_deref(), Some("1"));
        assert!(body.starts_with('{'), "{path}: {body}");
    }
    // A `POST` is not a discovery answer, and the route says so rather than pretending.
    let (status, _, _) = ask(addr, "POST", "/v1/info", None);
    assert_eq!(status, 405);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/v1/info` is the one round trip that tells a client everything it needs before it authenticates
/// (Q15: yes, it lists every route name, not paths).
#[test]
fn info_names_the_version_the_build_the_fences_and_the_routes() {
    let _env = lock_env();
    let (addr, dir, _serving) = bare_server("info");
    let (status, _, body) = ask(addr, "GET", "/v1/info", None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).expect("/v1/info is JSON");
    assert_eq!(v["protocol"], "1");
    // Q16: the L3 floor, named, and today the version itself.
    assert_eq!(v["oldest_client"], "1");
    assert_eq!(v["build"], letibot_bridge::exe_stamp::mine());
    assert_eq!(v["box"], HOST);
    assert_eq!(v["scopes_supported"], json!([]));
    assert_eq!(v["auth"]["bearer"], "opaque");
    assert_eq!(
        v["auth"]["authorization_servers"],
        json!([format!("http://{addr}")])
    );
    // Every fence is version 1: the `2` in the spec's example is not what this box writes.
    let fences = v["fences"].as_object().expect("fences is an object");
    assert_eq!(fences.len(), 7, "{body}");
    for name in [
        "letibot-tool",
        "letibot-card",
        "letibot-files",
        "letibot-notice",
        "letibot-media",
        "letibot-delivery",
        "letibot-ui",
    ] {
        assert_eq!(fences[name], json!(1), "{name}");
    }
    // Route NAMES, not paths, and only ones that exist today.
    let routes: Vec<&str> = v["routes"]
        .as_array()
        .expect("routes is an array")
        .iter()
        .map(|r| r.as_str().expect("a route name is a string"))
        .collect();
    assert!(routes.contains(&"chat.completions"), "{routes:?}");
    assert!(routes.contains(&"sessions.interrupt"), "{routes:?}");
    assert!(!routes.iter().any(|r| r.contains('/')), "{routes:?}");
    assert!(
        !routes.contains(&"token"),
        "{routes:?}: step 2 has no token endpoint"
    );
    assert!(
        !routes.contains(&"authorize"),
        "{routes:?}: step 2 has no authorize endpoint"
    );
    assert_golden("info.json", &unpin(pretty(&body), addr));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The two documents describe only what exists: nothing step 2 has not built is named, and the
/// one thing that does exist - an opaque bearer token issued by pairing - is.
#[test]
fn the_well_known_documents_name_only_what_exists() {
    let _env = lock_env();
    let (addr, dir, _serving) = bare_server("well-known");

    let (status, _, body) = ask(addr, "GET", "/.well-known/oauth-protected-resource", None);
    assert_eq!(status, 200, "{body}");
    let prm: Value = serde_json::from_str(&body).expect("the PRM is JSON");
    assert_eq!(prm["resource"], json!(format!("http://{addr}/")));
    assert_eq!(
        prm["authorization_servers"],
        json!([format!("http://{addr}")])
    );
    assert_eq!(prm["bearer_methods_supported"], json!(["header"]));
    assert_eq!(prm["scopes_supported"], json!([]));
    assert_golden(
        "well-known-protected-resource.json",
        &unpin(pretty(&body), addr),
    );

    let (status, _, body) = ask(addr, "GET", "/.well-known/oauth-authorization-server", None);
    assert_eq!(status, 200, "{body}");
    let as_doc: Value = serde_json::from_str(&body).expect("the metadata is JSON");
    assert_eq!(as_doc["issuer"], json!(format!("http://{addr}")));
    // RFC 8414 makes this REQUIRED; there is none to name, so it answers the empty set.
    assert_eq!(as_doc["response_types_supported"], json!([]));
    assert_eq!(as_doc["grant_types_supported"], json!([]));
    for absent in [
        "authorization_endpoint",
        "token_endpoint",
        "device_authorization_endpoint",
        "registration_endpoint",
        "introspection_endpoint",
        "revocation_endpoint",
    ] {
        assert!(
            as_doc.get(absent).is_none(),
            "{absent} is a step 2 endpoint and this document describes today: {body}"
        );
    }
    assert!(
        as_doc["note"]
            .as_str()
            .is_some_and(|n| n.contains("/v1/pair/start")),
        "the document must say where the token comes from: {body}"
    );
    assert_golden(
        "well-known-authorization-server.json",
        &unpin(pretty(&body), addr),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The stamps are on every answer, the challenge is on the `401` only, and the `401`'s body is
/// the one the browser of today reads: this step adds a head, it changes no answer.
#[test]
fn every_answer_carries_the_stamps_and_only_the_401_carries_the_challenge() {
    let _env = lock_env();
    let (addr, dir, _serving) = bare_server("stamps");
    let build = letibot_bridge::exe_stamp::mine().to_string();

    // (method, path, token, what the answer must be, whether it challenges)
    let cases = [
        ("GET", "/v1/models", Some(TOKEN_A), 200, false),
        ("GET", "/v1/models", None, 401, true),
        ("GET", "/v1/models", Some("wrong-token"), 401, true),
        ("GET", "/v1/no-such-route", Some(TOKEN_A), 404, false),
        ("POST", "/v1/models", Some(TOKEN_A), 405, false),
        ("GET", "/v1/info", None, 200, false),
    ];
    let mut said = String::new();
    for (method, path, token, want, challenges) in cases {
        let (status, head, body) = ask(addr, method, path, token);
        assert_eq!(status, want, "{method} {path}: {body}");
        assert_eq!(
            header(&head, "X-Letibot-Protocol").as_deref(),
            Some("1"),
            "{path}"
        );
        assert_eq!(
            header(&head, "X-Letibot-Build").as_deref(),
            Some(build.as_str()),
            "{path}"
        );
        let challenge = header(&head, "WWW-Authenticate");
        assert_eq!(challenge.is_some(), challenges, "{method} {path}: {head:?}");
        if challenges {
            assert_eq!(
                challenge.as_deref(),
                Some(format!("Bearer resource_metadata=\"http://{addr}/.well-known/oauth-protected-resource\"").as_str()),
                "{path}",
            );
        }
        // The length counts the build stamp and the address, which differ by box: it is checked
        // against the body here and masked in the golden.
        assert_eq!(
            header(&head, "Content-Length").as_deref(),
            Some(body.len().to_string().as_str()),
            "{method} {path}"
        );
        let head: Vec<String> = head
            .iter()
            .map(|l| {
                if l.starts_with("Content-Length:") {
                    "Content-Length: <len>".to_string()
                } else {
                    l.clone()
                }
            })
            .collect();
        said.push_str(&format!("{method} {path} -> {}\n", head.join("\n")));
        said.push_str(&body);
        said.push('\n');
    }
    assert_golden("stamps-on-every-answer.txt", &unpin(said.clone(), addr));

    // The body a client of today parses is unchanged by this step: the same message, the same
    // type, the same shape - only the head grew.
    let (_, _, body) = ask(addr, "GET", "/v1/models", None);
    let v: Value = serde_json::from_str(&body).expect("the 401 body is JSON");
    assert_eq!(
        v,
        json!({"error": {"message": "no bearer token: send `Authorization: Bearer <token>`", "type": "invalid_request_error"}}),
        "the 401 body changed"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_non_owner_token_is_403_not_owner_on_the_session_routes() {
    let _env = lock_env();
    let world = World::start("own", vec![Script::Text("ok".into())]);
    let addr = start_server(&world);
    for path in ["/v1/sessions", "/v1/hosts", "/v1/folders"] {
        let (status, body) = call(addr, "GET", path, Some(TOKEN_B), None);
        assert_eq!(status, 403, "{path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "not_owner", "{path}: {body}");
        if path == "/v1/sessions" {
            assert_golden(
                "sessions-403-not-owner.json",
                &normalise(&reply(status, &body), &volatile(&world)),
            );
        }
    }
    let (status, body) = call(
        addr,
        "POST",
        "/v1/sessions/s-not-here/wake",
        Some(TOKEN_B),
        Some("{}"),
    );
    assert_eq!(status, 403, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "not_owner", "{body}");
}

#[test]
fn the_sessions_list_shows_a_stopped_session_and_the_live_one() {
    let _env = lock_env();
    let world = World::start("lst", vec![Script::Text("ok".into())]);
    expose(&world);
    let stopped = "s-head-stopped";
    let store = Store::open(&world.store_path).expect("the store");
    // The list is ordered by `last_activity_ms`, newest first, and the daemon's row for the live
    // session is written a few milliseconds before the stopped row this test writes: measured at 3
    // ms, and on a loaded box the two land the other way round and the golden's order flips. Wait
    // out the margin, so the stopped row is the newer of the two however late the daemon's landed.
    let live_ms = store
        .session(&world.session)
        .expect("the store answers")
        .expect("the daemon wrote its row")
        .last_activity_ms;
    let now_ms = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    };
    while now_ms() < live_ms + 50 {
        std::thread::sleep(Duration::from_millis(10));
    }
    store
        .put_session(&SessionRecord {
            id: stopped.into(),
            title: Some("stopped one".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a stopped stored session");
    store
        .set_remote_control(stopped, true)
        .expect("remote control on the stopped row");
    // The panel is remote control. A session nobody exposed is not one of its rows, and
    // neither is a subagent - not even one with `/remote-control` on by somebody's hand.
    store
        .put_session(&SessionRecord {
            id: "s-head-plain".into(),
            title: Some("plain one".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session that was never exposed");
    store
        .put_session(&SessionRecord {
            id: "s-head-child".into(),
            title: Some("a child".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: Some(world.session.clone()),
        })
        .expect("a subagent");
    store
        .set_remote_control("s-head-child", true)
        .expect("remote control on the child row");
    let addr = start_server(&world);
    let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let sessions = v["sessions"].as_array().unwrap();
    let stopped_row = sessions
        .iter()
        .find(|r| r["id"] == stopped)
        .expect("the stopped row");
    assert_eq!(stopped_row["state"], "stopped", "{body}");
    assert_eq!(stopped_row["live"], false, "{body}");
    assert_eq!(stopped_row["open_cards"], 0, "{body}");
    assert_eq!(stopped_row["title"], "stopped one", "{body}");
    assert_eq!(stopped_row["llm"], "glm", "{body}");
    assert_eq!(stopped_row["host"], "local", "{body}");
    assert_eq!(stopped_row["workspace"], world.worktree(), "{body}");
    assert_eq!(stopped_row["remote_control"], true, "{body}");
    // A row a wake can act on carries no holder: the key is always drawn, `null` when nobody
    // else holds the session.
    assert_eq!(stopped_row["held"], Value::Null, "{body}");
    let live_row = sessions
        .iter()
        .find(|r| r["id"] == world.session.as_str())
        .expect("the live row");
    assert_eq!(live_row["live"], true, "{body}");
    assert_eq!(live_row["remote_control"], true, "{body}");
    assert_eq!(live_row["state"], "idle", "{body}");
    assert_eq!(
        live_row["held"],
        Value::Null,
        "its own daemon holds it: {body}"
    );
    assert!(
        sessions.iter().all(|r| r["id"] != "s-head-plain"),
        "a session with `/remote-control` off is not a panel row: {body}"
    );
    assert!(
        sessions.iter().all(|r| r["id"] != "s-head-child"),
        "a subagent is not a panel row: {body}"
    );
    assert_golden(
        "sessions-list.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    // `?all=1` is the escape for a caller that wants the whole box: the panel's filter off, the
    // head's own list. A subagent stays off it - `head_rows` has never listed one.
    let (status, body) = call(addr, "GET", "/v1/sessions?all=1", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let all: Vec<&str> = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(
        all.contains(&stopped),
        "the exposed row is still here: {body}"
    );
    assert!(all.contains(&"s-head-plain"), "`?all=1`: {body}");
    assert!(
        !all.contains(&"s-head-child"),
        "a subagent never is: {body}"
    );
}

/// `?archived=1` does not widen the panel. Both of the panel's store reads skip an archived row,
/// so the flag shows through only beside `?all=1`, where it adds the archived rows to the head's
/// own list. A row a wake would refuse is not a conversation a remote operator can act on.
#[test]
fn an_archived_session_is_a_row_of_all_and_of_nothing_else() {
    let _env = lock_env();
    let world = World::start("lst-arch", vec![Script::Text("ok".into())]);
    expose(&world);
    const AWAY: &str = "s-head-archived";
    stored_and_exposed(&world, AWAY, "put away");
    Store::open(&world.store_path)
        .expect("the store")
        .set_archived(AWAY, true, Some("legacy, no owner row"))
        .expect("the archive");
    let addr = start_server(&world);
    let ids = |path: &str| -> Vec<String> {
        let (status, body) = call(addr, "GET", path, Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["id"].as_str())
            .map(str::to_string)
            .collect()
    };
    let listed = |path: &str| ids(path).iter().any(|id| id == AWAY);
    for path in ["/v1/sessions", "/v1/sessions?archived=1"] {
        assert!(
            !listed(path),
            "`{path}` is the panel, and what is put away is not one of its rows"
        );
    }
    assert!(
        !listed("/v1/sessions?all=1"),
        "`?all=1` alone is the head's list of what is in sight"
    );
    assert!(
        listed("/v1/sessions?all=1&archived=1"),
        "`?all=1&archived=1` is where the flag shows"
    );
}

/// A session another live process holds says so in the list, with the holder: its box, its pid,
/// when the claim was taken, and the holding daemon's folder when a runtime record places its
/// pid. A dead claim is not held, and neither is a row its own daemon answers with: each is a
/// row a wake can act on, so a client shows Wake there and only there.
#[test]
fn a_session_held_elsewhere_says_so_in_the_list() {
    let _env = lock_env();
    let world = World::start("heldlst", vec![Script::Text("ok".into())]);
    expose(&world);
    for (id, title) in [
        ("s-head-held-box", "held by another box"),
        ("s-head-held-head", "held by another head"),
        ("s-head-held-dead", "held by a dead pid"),
        ("s-head-held-free", "held by nobody"),
    ] {
        stored_session(&world, id, title);
    }
    let store = Store::open(&world.store_path).expect("the store");
    let host = letibot_harnessd::mergequeue::lease::this_daemon()
        .host
        .clone();
    let now = letibot_sessionlog::registry::now_ms();
    store
        .claim_session_writer("s-head-held-box", "box2/4242/1", 4242, "box2", now, 0)
        .expect("a process on another box holds it");
    // A runtime record placing that pid's daemon in a folder of its own, the way a launcher
    // leaves one beside a socket: it is what names the holding head.
    std::fs::write(
        world.rundir.join("holder.json"),
        json!({ "workspace": "/holder/wt", "pid": 1, "socket": "holder.sock" }).to_string(),
    )
    .expect("the holder's record");
    store
        .claim_session_writer("s-head-held-head", "elsewhere/1/1", 1, &host, now, 0)
        .expect("another daemon on this box holds it");
    let mut dead = std::process::Command::new("true")
        .spawn()
        .expect("a process to die");
    let dead_pid = dead.id();
    dead.wait().expect("it ran");
    store
        .claim_session_writer("s-head-held-dead", "gone/1/1", dead_pid, &host, now, 0)
        .expect("a claim its process no longer backs");

    let addr = start_server(&world);
    let (status, body) = call(addr, "GET", "/v1/sessions?all=1", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let row = |id: &str| {
        v["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("`{id}` is a row: {body}"))
    };
    let by_box = row("s-head-held-box");
    assert_eq!(by_box["state"], "stopped", "{body}");
    assert_eq!(by_box["live"], false, "{body}");
    assert_eq!(by_box["held"]["box"], "box2", "{body}");
    assert_eq!(by_box["held"]["pid"], 4242, "{body}");
    assert_eq!(by_box["held"]["head"], Value::Null, "{body}");
    assert_eq!(by_box["held"]["since_ms"], now, "{body}");
    let by_head = row("s-head-held-head");
    assert_eq!(by_head["held"]["box"], host, "{body}");
    assert_eq!(by_head["held"]["pid"], 1, "{body}");
    assert_eq!(by_head["held"]["head"], "/holder/wt", "{body}");
    assert_eq!(by_head["held"]["since_ms"], now, "{body}");
    for free in [
        "s-head-held-dead",
        "s-head-held-free",
        world.session.as_str(),
    ] {
        assert_eq!(row(free)["held"], Value::Null, "`{free}`: {body}");
    }
    // And a held row is the one a wake refuses, by the same rule the list read.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/sessions/s-head-held-box/wake",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "held_elsewhere",
        "{body}"
    );
}

/// A stored session the daemon does not hold, on its folder's own worktree.
fn stored_session(world: &World, id: &str, title: &str) {
    let store = Store::open(&world.store_path).expect("the store");
    // Rows are stamped by the millisecond and listed newest first: a row stamped in the world's
    // own millisecond is not newer than it, and the tie lists the live row first.
    if let Some(own) = store.session(&world.session).ok().flatten() {
        while wall_ms() <= own.created_ms {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    store
        .put_session(&SessionRecord {
            id: id.into(),
            title: Some(title.into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a stored session the daemon does not hold");
}

/// `POST /v1/sessions/<id>/wake` brings a stored session back into its folder's daemon and
/// turns `/remote-control on`: the row answers as `GET /v1/sessions` spells it, and `/v1/models`
/// lists it.
#[test]
fn waking_a_stored_session_resumes_it_and_exposes_it() {
    let _env = lock_env();
    let world = World::start("wake", vec![Script::Text("ok".into())]);
    expose(&world);
    const WOKEN: &str = "s-head-woken";
    stored_session(&world, WOKEN, "woken one");
    let addr = start_server(&world);
    let (status, body) = call(
        addr,
        "POST",
        &format!("/v1/sessions/{WOKEN}/wake"),
        Some(TOKEN_A),
        Some(r#"{"model":"glm/glm-5.3-flashx-legal"}"#),
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["session"]["id"], WOKEN, "{body}");
    assert_eq!(v["session"]["title"], "woken one", "{body}");
    assert_eq!(v["session"]["live"], true, "{body}");
    assert_eq!(v["session"]["state"], "idle", "{body}");
    assert_eq!(v["session"]["remote_control"], true, "{body}");
    assert_eq!(v["session"]["llm"], "glm/glm-5.3-flashx-legal", "{body}");
    assert_golden(
        "sessions-wake-200.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["session_id"] == WOKEN),
        "the woken session answers `/v1/models`: {body}"
    );
}

fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A stored session with `/remote-control` on that no daemon holds, under the given title.
fn stored_and_exposed(world: &World, id: &str, title: &str) {
    stored_session(world, id, title);
    let store = Store::open(&world.store_path).expect("the store");
    store
        .set_remote_control(id, true)
        .expect("remote control on the stored row");
}

/// A stopped session is still a model, and the list says which is which. LibreChat refuses a
/// whole conversation whose stored model id is not on the list, so a session that is merely asleep
/// has to stay there - with the word that says it is. The key is additive: every other field of a
/// running row is what it was. The engine answer is pinned off: the golden is the sessions alone,
/// on a box that runs `claude` as much as on one that does not.
#[test]
fn models_lists_a_stopped_session_and_says_it_is_stopped() {
    let _env = lock_env();
    let world = World::start("mdl-stopped", vec![Script::Text("ok".into())]);
    expose(&world);
    const SLEEPING: &str = "s-head-model-sleeping";
    stored_and_exposed(&world, SLEEPING, "sleeping one");
    let addr = start_server_engine(&world, false);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().unwrap();
    let live = data
        .iter()
        .find(|m| m["session_id"] == world.session.as_str())
        .expect("the live row");
    assert_eq!(live["state"], "running", "{body}");
    let stopped = data
        .iter()
        .find(|m| m["session_id"] == SLEEPING)
        .expect("the stopped row is listed too");
    assert_eq!(stopped["state"], "stopped", "{body}");
    assert_eq!(stopped["id"], "sleeping one@testbox", "{body}");
    assert_eq!(stopped["object"], "model", "{body}");
    assert_eq!(stopped["owned_by"], "letibot", "{body}");
    assert_golden(
        "models-stopped.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
}

/// Each `/v1/models` row carries the additive `project` its session is in, spelled as
/// `GET /v1/sessions` spells it: the registry's name for the folder, and null for a row that
/// names no folder. The folder no registry row holds is its own auto label (the golden above
/// pins that one).
#[test]
fn a_models_row_carries_the_project_its_session_is_in() {
    let _env = lock_env();
    let world = World::start("mdl-project", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("mdl-project");
    const PARKED: &str = "s-head-model-parked";
    const NO_FOLDER: &str = "s-head-model-nofolder";
    stored_and_exposed(&world, PARKED, "parked one");
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: NO_FOLDER.into(),
            title: Some("no folder".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: String::new(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a row with no folder");
    store.set_remote_control(NO_FOLDER, true).unwrap();
    std::fs::write(
        world.dir.path().join("projects.toml"),
        format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\n",
            world.worktree()
        ),
    )
    .unwrap();
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().expect("models");
    let project_of = |session: &str| {
        data.iter()
            .find(|m| m["session_id"] == session)
            .unwrap_or_else(|| panic!("{session} is listed: {body}"))["project"]
            .clone()
    };
    assert_eq!(project_of(&world.session), "demo", "{body}");
    assert_eq!(project_of(PARKED), "demo", "{body}");
    assert_eq!(project_of(NO_FOLDER), Value::Null, "{body}");

    // The same value `/v1/sessions` gives the same session: one projector, one answer.
    let (status, body) = call(addr, "GET", "/v1/sessions?all=1", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    for row in v["sessions"].as_array().expect("sessions") {
        let id = row["id"].as_str().unwrap_or("");
        if let Some(m) = data.iter().find(|m| m["session_id"] == id) {
            assert_eq!(
                row["project"], m["project"],
                "`{id}` answers one project on both lists: {body}"
            );
        }
    }
}

/// The chat itself wakes. The id stayed on `/v1/models` as `stopped`, the owner's message
/// arrives, and the stream opens by saying the session was stopped and what waking it cost - then
/// answers, with the model and the point the session's own row holds.
#[test]
fn a_chat_on_a_stopped_session_wakes_it_says_so_and_answers() {
    let _env = lock_env();
    let world = World::start("chatwake", vec![Script::Text("the woken answer".into())]);
    expose(&world);
    const SLEEPING: &str = "s-head-chat-sleeping";
    stored_and_exposed(&world, SLEEPING, "sleeping chat");
    let addr = start_server(&world);
    let body = json!({
        "model": SLEEPING,
        "stream": true,
        "messages": [{"role": "user", "content": "are you back?"}],
    })
    .to_string();
    let (status, out) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{out}");
    let content = streamed_content(&sse_chunks(&out));
    let notice = fence_json(&content, "notice").expect("the wake says itself: {out}");
    assert_eq!(notice["code"], "session_woken", "{out}");
    assert_eq!(notice["level"], "info", "{out}");
    assert_eq!(notice["version"], 1, "{out}");
    assert!(
        notice["text"]
            .as_str()
            .unwrap_or_default()
            .contains("was stopped")
    );
    assert!(
        content.starts_with("```letibot-notice"),
        "the wake is the stream's first paragraph: {content}"
    );
    assert!(content.contains("the woken answer"), "{content}");
    // The prompt went to the session that was asleep, not to the world's own: its words are in
    // the body the fake provider was asked with.
    let asked = world.fake.requests();
    assert!(
        asked.iter().any(|r| r.contains("are you back?")),
        "the prompt reached the woken session: {asked:?}"
    );
    assert_golden("completion-wake.sse", &normalise(&out, &volatile(&world)));
    // And it is a running model now - the same id, no longer `stopped`.
    let (_, out) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    let v: Value = serde_json::from_str(&out).unwrap();
    let row = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["session_id"] == SLEEPING)
        .expect("the woken row");
    assert_eq!(row["state"], "running", "{out}");
}

/// Only the owner wakes a stopped session. A token that reaches the port but is not the
/// owner gets the refusal, with the call that would have worked, and nothing is started.
#[test]
fn a_chat_on_a_stopped_session_is_refused_to_a_token_that_is_not_the_owner() {
    let _env = lock_env();
    let world = World::start("chatwake404", vec![Script::Text("ok".into())]);
    expose(&world);
    const SLEEPING: &str = "s-head-chat-sleeping-2";
    stored_and_exposed(&world, SLEEPING, "sleeping two");
    let addr = start_server_tokens(
        &world,
        None,
        None,
        None,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B} sessions={SLEEPING}\n"),
    );
    let body = json!({
        "model": SLEEPING,
        "stream": false,
        "messages": [{"role": "user", "content": "wake up"}],
    })
    .to_string();
    let (status, out) = call(addr, "POST", PATH_CHAT, Some(TOKEN_B), Some(&body));
    assert_eq!(status, 404, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "session_stopped", "{out}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("/wake"),
        "the refusal says what would wake it: {out}"
    );
    let rows = head_api::exposed(&world.store_path, &world.rundir, HOST).expect("exposed rows");
    assert!(
        rows.iter().all(|r| r.session_id != SLEEPING),
        "a token that may not wake it started nothing: {rows:?}"
    );
    assert_golden(
        "chat-stopped-not-owner.json",
        &normalise(&reply(status, &out), &volatile(&world)),
    );
}

/// A wake that cannot bring its daemon up is a failure, and it says so with the reason rather
/// than answering as if the message had been sent.
#[test]
fn a_chat_on_a_session_whose_daemon_cannot_come_up_is_wake_failed() {
    let _env = lock_env();
    let world = World::start("chatwake502", vec![Script::Text("ok".into())]);
    expose(&world);
    const NOWHERE: &str = "s-head-chat-nowhere";
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: NOWHERE.into(),
            title: Some("nowhere one".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: format!("{}/no-such-tree", world.worktree()),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a session on a tree that is not there");
    store
        .set_remote_control(NOWHERE, true)
        .expect("remote control on the row");
    let addr = start_server(&world);
    let body = json!({
        "model": NOWHERE,
        "stream": false,
        "messages": [{"role": "user", "content": "wake up"}],
    })
    .to_string();
    let (status, out) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 502, "{out}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["error"]["code"], "wake_failed", "{out}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains(NOWHERE),
        "the failure names the session it could not wake: {out}"
    );
}

/// A session the store does not hold is no session to wake, and the answer is the daemon's
/// own `not_in_store` refusal.
#[test]
fn waking_a_session_the_store_does_not_hold_is_404() {
    let _env = lock_env();
    let world = World::start("wake404", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let (status, body) = call(
        addr,
        "POST",
        "/v1/sessions/s-not-here/wake",
        Some(TOKEN_A),
        Some("{}"),
    );
    assert_eq!(status, 404, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "not_in_store", "{body}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("\"s-not-here\""),
        "{body}"
    );
    assert_golden(
        "sessions-wake-404.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
}

/// A stored session another live process holds is refused `held_elsewhere`, and stays off
/// `/v1/models`.
#[test]
fn waking_a_session_held_elsewhere_is_409() {
    let _env = lock_env();
    let world = World::start("wake409", vec![Script::Text("ok".into())]);
    expose(&world);
    const HELD: &str = "s-head-held";
    stored_session(&world, HELD, "held one");
    let store = Store::open(&world.store_path).expect("the store");
    store
        .claim_session_writer(
            HELD,
            "elsewhere/1/1",
            1,
            &letibot_harnessd::mergequeue::lease::this_daemon().host,
            1_000,
            0,
        )
        .expect("another live process holds the session");
    let addr = start_server(&world);
    let (status, body) = call(
        addr,
        "POST",
        &format!("/v1/sessions/{HELD}/wake"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 409, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "held_elsewhere", "{body}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("held by another daemon"),
        "{body}"
    );
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["session_id"] != HELD),
        "a session held elsewhere is not exposed: {body}"
    );
}

/// A wake that names nothing this box can wake on is refused before anything is started, and
/// only `POST` is the wake route.
#[test]
fn a_wake_refuses_a_body_or_model_it_cannot_read() {
    let _env = lock_env();
    let world = World::start("wakebad", vec![Script::Text("ok".into())]);
    expose(&world);
    const STORED: &str = "s-head-stored";
    stored_session(&world, STORED, "stored one");
    let addr = start_server(&world);
    let path = format!("/v1/sessions/{STORED}/wake");
    let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 405, "{body}");
    let (status, body) = call(addr, "POST", &path, Some(TOKEN_A), Some("not json"));
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "invalid_request", "{body}");
    let (status, body) = call(addr, "POST", &path, Some(TOKEN_A), Some(r#"{"model":""}"#));
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "invalid_request", "{body}");
    let (status, body) = call(
        addr,
        "POST",
        &path,
        Some(TOKEN_A),
        Some(r#"{"model":"no-such-door/nope"}"#),
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "invalid_model", "{body}");
    let rows = head_api::exposed(&world.store_path, &world.rundir, HOST).expect("exposed rows");
    assert!(
        rows.iter().all(|r| r.session_id != STORED),
        "a refused wake started nothing: {rows:?}"
    );
}

#[test]
fn hosts_and_folders_are_listed_for_an_owner() {
    let _env = lock_env();
    let world = World::start("hf", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let (status, body) = call(addr, "GET", "/v1/hosts", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["hosts"], json!(["local", "lab2x1", "lab3x1"]), "{body}");
    assert_golden(
        "hosts.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    let (status, body) = call(addr, "GET", "/v1/folders", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["folders"], json!([world.worktree()]), "{body}");
    assert_golden(
        "folders.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
}

#[test]
fn the_verb_routes_list_and_run_only_the_allowed_verbs() {
    let _env = lock_env();
    let world = World::start("verb", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let list = format!("/v1/sessions/{model}/verbs");
    let run = format!("/v1/sessions/{model}/verb");

    // Owner-only, like every route under /v1/sessions/.
    let (status, body) = call(addr, "GET", &list, Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "not_owner"
    );

    let (status, body) = call(addr, "GET", &list, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let verbs: Vec<&str> = v["verbs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["verb"].as_str().unwrap())
        .collect();
    assert_eq!(verbs.first(), Some(&"compact"), "{body}");
    for (verb, args) in [
        ("models", "[NAME"),
        ("effort", "[off|low"),
        ("remote-control", "[on|off|status]"),
    ] {
        let row = v["verbs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["verb"] == verb)
            .unwrap_or_else(|| panic!("{verb} is listed: {body}"));
        assert!(
            row["args"].as_str().unwrap().starts_with(args),
            "{verb}: {row}"
        );
        assert!(!row["about"].as_str().unwrap().is_empty(), "{verb}: {row}");
    }
    for absent in [
        "login",
        "logout",
        "gate",
        "supervise",
        "shadow",
        "log-level",
        "restart",
    ] {
        assert!(!verbs.contains(&absent), "{absent} is not listed: {body}");
    }
    assert_golden(
        "verbs.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // A daemon verb: the daemon's own reply, whole.
    let (status, body) = call(
        addr,
        "POST",
        &run,
        Some(TOKEN_A),
        Some(r#"{"line":"/effort"}"#),
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["verb"], "effort", "{body}");
    assert_eq!(v["ok"], true, "{body}");
    assert!(v["text"].as_str().unwrap().contains("effort"), "{body}");
    assert_golden(
        "verb-200-effort.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // `/compact` is the head's own verb: the TUI's keystroke sends `CompactSession`, and the
    // daemon has no slash reply for it, so head-api answers with what it asked for.
    let (status, body) = call(
        addr,
        "POST",
        &run,
        Some(TOKEN_A),
        Some(r#"{"line":"/compact"}"#),
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["verb"], "compact", "{body}");
    assert_eq!(v["ok"], true, "{body}");
    assert_golden(
        "verb-200-compact.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // A person's verb: known to the daemon, not for a chat.
    let (status, body) = call(
        addr,
        "POST",
        &run,
        Some(TOKEN_A),
        Some(r#"{"line":"/login chat"}"#),
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "verb_not_allowed", "{body}");
    assert_golden(
        "verb-400-not-allowed.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    let (status, body) = call(
        addr,
        "POST",
        &run,
        Some(TOKEN_A),
        Some(r#"{"line":"/restart"}"#),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("launcher"), "{body}");

    // A word nobody knows, and a line that is not a verb at all.
    let (status, body) = call(
        addr,
        "POST",
        &run,
        Some(TOKEN_A),
        Some(r#"{"line":"/frobnicate"}"#),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "unknown_verb"
    );
    let (status, body) = call(
        addr,
        "POST",
        &run,
        Some(TOKEN_A),
        Some(r#"{"line":"compact"}"#),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "unknown_verb"
    );

    // Wrong method and an unknown model answer as the other routes do.
    let (status, _) = call(addr, "POST", &list, Some(TOKEN_A), Some("{}"));
    assert_eq!(status, 405);
    let (status, body) = call(addr, "GET", &run, Some(TOKEN_A), None);
    assert_eq!(status, 405, "{body}");
    let (status, _) = call(
        addr,
        "POST",
        "/v1/sessions/nobody@testbox/verb",
        Some(TOKEN_A),
        Some(r#"{"line":"/effort"}"#),
    );
    assert_eq!(status, 404);
}

#[test]
fn exposed_drops_a_session_that_is_not_live_in_an_up_daemon() {
    let _env = lock_env();
    let world = World::start("exp", vec![Script::Text("ok".into())]);
    expose(&world);
    let stopped = "s-head-stopped";
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: stopped.into(),
            title: Some("stopped one".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("a stored session the daemon does not hold");
    store
        .set_remote_control(stopped, true)
        .expect("remote control on the stopped row");
    let rows = head_api::exposed(&world.store_path, &world.rundir, HOST).expect("exposed rows");
    assert!(
        rows.iter().any(|r| r.session_id == world.session),
        "the live session is exposed: {rows:?}"
    );
    assert!(
        rows.iter().all(|r| r.session_id != stopped),
        "a stored session the daemon does not hold must not be exposed: {rows:?}"
    );
}

/// What `GET /v1/models` lists is the exposed sessions and nothing else. The engine answer is
/// pinned off, so the count is the same on a box that has `claude` installed as on one that has
/// not.
#[test]
fn models_lists_only_the_sessions_with_remote_control_on() {
    let _env = lock_env();
    let world = World::start("models", vec![Script::Text("ok".into())]);
    let addr = start_server_engine(&world, false);
    let expected = model_id(&world);

    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["data"].as_array().unwrap().len(), 0, "{body}");

    expose(&world);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().unwrap();
    assert_eq!(data.len(), 1, "{body}");
    assert_eq!(data[0]["id"], expected, "{body}");
    assert_eq!(data[0]["object"], "model");
    assert_eq!(data[0]["session_id"], world.session, "{body}");
}

/// The other side of the pin: a box that runs Claude Code lists its models too, after its
/// sessions, so a chat can START a session on one. Six rows - the engine and one per model - each
/// with the id a completion names and the label a person reads, and no `session_id`, since an
/// engine is no session to speak to. Pinned on the probe and not on the runner's `PATH`, so the
/// six are six on every box, with `claude` installed or without it.
#[test]
fn the_claude_code_models_are_listed_on_a_box_that_runs_the_engine() {
    let _env = lock_env();
    let world = World::start("models-claude", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server_engine(&world, true);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let data = v["data"].as_array().unwrap();
    let engine: Vec<&Value> = data.iter().filter(|r| r.get("engine").is_some()).collect();
    let ids: Vec<&str> = engine
        .iter()
        .map(|r| r["id"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        ids,
        vec![
            "claude",
            "claude/opus5.6",
            "claude/opus5.5",
            "claude/sonnet5.6",
            "claude/haiku5.5",
            "claude/fable5.2",
        ],
        "{body}"
    );
    assert_eq!(engine[0]["label"], "Claude Code", "{body}");
    assert_eq!(engine[1]["label"], "Claude Code · opus5.6", "{body}");
    for row in &engine {
        assert_eq!(row["object"], "model", "{body}");
        assert_eq!(row["owned_by"], "letibot", "{body}");
        assert_eq!(row["engine"], "claude-code", "{body}");
        assert_eq!(row["created"], 0, "{body}");
        assert!(
            row.get("session_id").is_none(),
            "an engine is no session: {row}"
        );
    }
    // The sessions are the rest of the list, and they come first: `created` is 0 for an engine.
    assert_eq!(data.len(), engine.len() + 1, "{body}");
    assert_eq!(data[0]["session_id"], world.session, "{body}");
}

#[test]
fn a_non_streaming_completion_answers_one_json() {
    let _env = lock_env();
    let world = World::start("oneshot", vec![Script::Text("one-shot-marker".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": false,
        "messages": [{"role": "user", "content": "say hi"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"));
    assert_eq!(v["object"], "chat.completion", "{body}");
    assert_eq!(v["choices"][0]["message"]["role"], "assistant");
    assert_eq!(v["choices"][0]["message"]["content"], "one-shot-marker");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
}

#[test]
fn a_completion_sends_only_the_last_message_and_streams_text_reasoning_tools_in_order() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"reasoning_content":"thinking-marker"}}]}),
            json!({"choices":[{"delta":{"content":"checking-marker: "}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_1",
                "function": { "name": "read", "arguments": "{\"path\":\"notes.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":9}}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("stream", script);
    std::fs::write(world.worktree.join("notes.txt"), "412 passed\n").unwrap();
    expose(&world);
    let addr = start_server(&world);

    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [
            {"role": "user", "content": "OLD-HISTORY-MARKER must never reach the session"},
            {"role": "assistant", "content": "old reply"},
            {"role": "user", "content": "read the notes"},
        ],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
    let chunks = sse_chunks(&body);

    // What LibreChat sent as history is not in the model request: only the last user line.
    let requests = world.fake.requests();
    assert_eq!(requests.len(), 2, "one round before the tool, one after");
    assert!(requests[0].contains("read the notes"), "{}", requests[0]);
    assert!(
        !requests[0].contains("OLD-HISTORY-MARKER"),
        "the history LibreChat resends must not reach the model: {}",
        requests[0]
    );

    // Text, reasoning and the tool line come out in the order the session produced them.
    let mut seen: Vec<String> = Vec::new();
    for c in &chunks {
        if let Some(r) = delta_field(c, "reasoning_content") {
            seen.push(format!("reasoning:{r}"));
        }
        if let Some(t) = delta_field(c, "content") {
            if t.contains("> read: notes.txt - ok") {
                seen.push("tool:read".into());
            } else if !t.trim().is_empty() {
                seen.push(format!("content:{t}"));
            }
        }
    }
    let content = streamed_content(&chunks);
    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    assert_eq!(tool["version"], 1, "{tool}");
    assert_eq!(tool["name"], "read", "{tool}");
    assert_eq!(tool["target"], "notes.txt", "{tool}");
    assert_eq!(tool["outcome"], "ok", "{tool}");
    assert_eq!(tool["summary"], "1| 412 passed", "{tool}");
    assert!(
        tool["output"]
            .as_str()
            .is_some_and(|o| o.contains("412 passed")),
        "the tool output travels in the fence: {tool}"
    );
    assert!(
        content.contains("> read: notes.txt - ok, 1| 412 passed"),
        "the plain-text fallback line stays: {content}"
    );
    let reasoning_at = seen
        .iter()
        .position(|s| s == "reasoning:thinking-marker")
        .unwrap_or_else(|| panic!("no reasoning chunk: {seen:?}\n{body}"));
    let text_at = seen
        .iter()
        .position(|s| s == "content:checking-marker: ")
        .unwrap_or_else(|| panic!("no text chunk: {seen:?}\n{body}"));
    let tool_at = seen
        .iter()
        .position(|s| s == "tool:read")
        .unwrap_or_else(|| panic!("no compact tool line: {seen:?}\n{body}"));
    let done_at = seen
        .iter()
        .position(|s| s == "content:done-marker")
        .unwrap_or_else(|| panic!("no final text: {seen:?}\n{body}"));
    assert!(
        reasoning_at < text_at && text_at < tool_at && tool_at < done_at,
        "wrong order: {seen:?}"
    );
    assert_eq!(streamed_reasoning(&chunks), "thinking-marker");
    assert!(streamed_content(&chunks).ends_with("done-marker"));
    let last = chunks.last().expect("a final chunk");
    assert_eq!(last["choices"][0]["finish_reason"], "stop", "{last}");

    // The record row is the operator's own, exactly what was sent.
    let hub = world.registry.get(&world.session).expect("the hub");
    let snap = hub.snapshot();
    let row = snap
        .items
        .iter()
        .find_map(|i| match &i.item {
            Some(letibot_transcript::TranscriptItem::User { parts, speaker }) => {
                let text = parts
                    .iter()
                    .filter_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (text == "read the notes").then(|| speaker.clone())
            }
            _ => None,
        })
        .expect("the prompt row on the record");
    assert_eq!(
        row,
        letibot_transcript::Speaker::Operator,
        "a LibreChat message is the operator's row, not an agent's"
    );
}

/// The words typed into a chat are the operator's own, whatever the token's label says. A
/// token paired through `/login chat` is stored under `librechat:<account>`, and the head's
/// identity is that label under the same prefix again - so an identity that ever signs a prompt
/// signs the person's words as someone else's, and the model answers a peer's line with silence.
#[test]
fn a_chats_prompt_is_the_operators_words_and_not_its_identitys() {
    let _env = lock_env();
    const PAIRED: &str = "tok-paired-not-a-real-one";
    let world = World::start("r718spk", vec![Script::Text("noted".into())]);
    expose(&world);
    let addr = start_server_tokens(
        &world,
        None,
        None,
        None,
        &format!("librechat:dead {PAIRED} 2026-12-21 owner\n"),
    );
    let body = json!({
        "model": model_id(&world),
        "stream": true,
        "messages": [{ "role": "user", "content": "plum" }],
    })
    .to_string();
    let (status, streamed) = call(addr, "POST", PATH_CHAT, Some(PAIRED), Some(&body));
    assert_eq!(status, 200, "{streamed}");
    assert_eq!(
        speaker_of(&world, &world.session, "plum"),
        Some(letibot_transcript::Speaker::Operator),
        "a chat's prompt is the operator's row, whatever the token's label"
    );
    // And what the model was SENT: the operator's words, exactly. A peer's row is signed
    // `handle: words`, so a handle in front of them is the model reading its operator as another
    // agent - and it answers another agent's line with silence.
    let sent = world
        .fake
        .requests()
        .iter()
        .filter_map(|r| serde_json::from_str::<serde_json::Value>(r).ok())
        .filter_map(|r| {
            r["messages"]
                .as_array()?
                .iter()
                .filter_map(|m| m["content"].as_str())
                .find(|c| c.contains("plum"))
                .map(str::to_string)
        })
        .next()
        .expect("the prompt reached the provider");
    assert_eq!(
        sent, "plum",
        "the model was sent the operator's words, unsigned"
    );
}

/// The same, beside a turn that is already running - the lane that turns the prompt into a
/// `SteeringMessage`, which is where a head's prompt can become another agent's line.
#[test]
fn a_chats_steer_into_a_running_turn_is_the_operators_words() {
    let _env = lock_env();
    const PAIRED: &str = "tok-paired-not-a-real-one";
    let gate = Gate::new();
    let world = World::start("steersp", held_tool_turn(&gate));
    expose(&world);
    let addr = start_server_tokens(
        &world,
        None,
        None,
        None,
        &format!("librechat:dead {PAIRED} 2026-12-21 owner\nalice {TOKEN_A} 2026-12-21 owner\n"),
    );
    let model = model_id(&world);
    let first = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(PAIRED),
        Some(&chat_lane_body(&model, "open a long turn", None)),
    );
    wait_running_turn(addr, &model);
    wait_output(&world);
    let steer = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(PAIRED),
        Some(&chat_lane_body(&model, "STEER-PLUM", Some("steer"))),
    );
    wait_prompt_held(&world, "STEER-PLUM");
    gate.release();
    let (status, body) = read_all(steer);
    assert_eq!(status, 200, "{body}");
    let _ = read_all(first);
    assert_eq!(
        speaker_of(&world, &world.session, "STEER-PLUM"),
        Some(letibot_transcript::Speaker::Operator),
        "a steered chat prompt is still the operator's row"
    );
    let sent = world
        .fake
        .requests()
        .iter()
        .find(|r| r.contains("STEER-PLUM"))
        .expect("the steer reached the model")
        .clone();
    assert!(
        !sent.contains("librechat:"),
        "the model read a handle in front of the operator's words: {sent}"
    );
}

#[test]
fn a_tool_fence_bounds_a_large_output() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_big",
                "function": { "name": "read", "arguments": "{\"path\":\"big.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("bound", script);
    let big: String = (1..=100)
        .map(|_| format!("{}\n", "x".repeat(100)))
        .collect();
    std::fs::write(world.worktree.join("big.txt"), big).unwrap();
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "read the big file"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    let output = tool["output"].as_str().expect("bounded output");
    assert!(
        output.len() <= 4100,
        "the fence output is bounded, got {} chars",
        output.len()
    );
    assert!(
        output.contains("truncated"),
        "the bound is visible: {output}"
    );
    assert!(
        tool["summary"].as_str().is_some(),
        "the summary is the first line: {tool}"
    );
}

/// The rules a session needs so a file-editing call RUNS: a diff is only on the wire once the
/// tool has changed a file, and with no rule the call raises a permission card and the stream
/// ends there.
fn write_allowed() -> letibot_tools::permission::Ruleset {
    use letibot_tools::permission::{Action, Rule};
    vec![
        Rule::new("write", "*", Action::Allow),
        Rule::new("edit", "*", Action::Allow),
    ]
}

/// The parity with the TUI's edit card: a file-editing tool result carries the change as a
/// bounded unified diff, and the turn that changed files ends with one `letibot-files` fence.
#[test]
fn an_edit_fence_carries_the_diff_and_the_turn_ends_with_the_files_fence() {
    let _env = lock_env();
    let script = vec![
        // `edit` refuses a file this session has not read, so the turn reads it first.
        Script::ToolCall {
            id: "call_read_1".into(),
            name: "read".into(),
            arguments: json!({"path": "notes.txt"}),
        },
        Script::ToolCall {
            id: "call_edit_1".into(),
            name: "edit".into(),
            arguments: json!({
                "path": "notes.txt",
                "old_string": "two\n",
                "new_string": "TWO\nthree\n",
            }),
        },
        Script::Text("done-marker".into()),
    ];
    let world = World::start_with_rules("editdiff", script, write_allowed());
    std::fs::write(world.worktree.join("notes.txt"), "one\ntwo\nfour\n").unwrap();
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "change the notes");
    assert_eq!(status, 200, "{body}");
    let chunks = sse_chunks(&body);
    let content = streamed_content(&chunks);

    let tool = fence_jsons(&content, "tool")
        .into_iter()
        .find(|v| v["id"] == "call_edit_1")
        .unwrap_or_else(|| panic!("the edit call's fence: {content}"));
    let edits = tool["edits"]
        .as_array()
        .unwrap_or_else(|| panic!("an edit fence carries its file diffs: {tool}"));
    assert_eq!(edits.len(), 1, "{tool}");
    let file = &edits[0];
    assert_eq!(file["path"], "notes.txt", "{file}");
    assert_eq!(file["created"], false, "{file}");
    assert_eq!(file["added"], 2, "{file}");
    assert_eq!(file["removed"], 1, "{file}");
    assert_eq!(file["truncated"], false, "{file}");
    let hunks = file["hunks"].as_array().expect("the file's hunks");
    assert_eq!(hunks.len(), 1, "{file}");
    let h = &hunks[0];
    // The excerpt is the whole three-line file, so the hunk is the whole file: @@ -1,3 +1,4 @@.
    assert_eq!(h["old_start"], 1, "{h}");
    assert_eq!(h["old_lines"], 3, "{h}");
    assert_eq!(h["new_start"], 1, "{h}");
    assert_eq!(h["new_lines"], 4, "{h}");
    let lines: Vec<(&str, Value, Value, &str)> = h["lines"]
        .as_array()
        .expect("the hunk's lines")
        .iter()
        .map(|l| {
            (
                l["op"].as_str().unwrap_or_default(),
                l["old"].clone(),
                l["new"].clone(),
                l["text"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        lines,
        vec![
            ("context", json!(1), json!(1), "one"),
            ("del", json!(2), Value::Null, "two"),
            ("add", Value::Null, json!(2), "TWO"),
            ("add", Value::Null, json!(3), "three"),
            ("context", json!(3), json!(4), "four"),
        ],
        "{h}"
    );

    // The turn's own summary: every file it changed, once, with the counts the card showed.
    let files = fence_json(&content, "files").expect("a letibot-files fence at the turn's end");
    assert_eq!(files["version"], 1, "{files}");
    assert_eq!(
        files["files"],
        json!([{"path": "notes.txt", "added": 2, "removed": 1, "created": false}]),
        "{files}"
    );
    assert!(
        content.contains("Files changed: `notes.txt` (+2 -1)"),
        "the plain-text fallback says it too: {content}"
    );
    // The summary is the LAST thing in the message: it closes the turn.
    let done_at = content.find("done-marker").expect("the turn's reply");
    let files_at = content.find("```letibot-files").expect("the files fence");
    assert!(files_at > done_at, "{content}");
    assert_golden(
        "completion-edit-diff.sse",
        &normalise(&body, &volatile(&world)),
    );
}

/// A created file has no old side: every line is an addition, and the summary says the turn made
/// the file.
#[test]
fn a_created_file_is_all_additions_in_the_fence_and_created_in_the_summary() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_write_1".into(),
            name: "write".into(),
            arguments: json!({"path": "new.rs", "content": "fn a() {}\nfn b() {}\n"}),
        },
        Script::Text("done-marker".into()),
    ];
    let world = World::start_with_rules("newdiff", script, write_allowed());
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "write the file");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));

    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    let file = &tool["edits"][0];
    assert_eq!(file["path"], "new.rs", "{file}");
    assert_eq!(file["created"], true, "{file}");
    assert_eq!(file["added"], 2, "{file}");
    assert_eq!(file["removed"], 0, "{file}");
    let h = &file["hunks"][0];
    assert_eq!(h["old_start"], 0, "a new file has no old side: {h}");
    assert_eq!(h["old_lines"], 0, "{h}");
    assert_eq!(h["new_start"], 1, "{h}");
    assert_eq!(h["new_lines"], 2, "{h}");
    let ops: Vec<&str> = h["lines"]
        .as_array()
        .expect("hunk lines")
        .iter()
        .map(|l| l["op"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(ops, vec!["add", "add"], "{h}");

    let files = fence_json(&content, "files").expect("the turn's files fence");
    assert_eq!(
        files["files"],
        json!([{"path": "new.rs", "added": 2, "removed": 0, "created": true}]),
        "{files}"
    );
    assert_golden(
        "completion-write-new-file.sse",
        &normalise(&body, &volatile(&world)),
    );
}

/// A call that changed no file says so with nothing: no `edits` key, and a turn that changed
/// nothing ends with no files fence - an empty card is not a fact.
#[test]
fn a_turn_that_changed_no_files_carries_neither_edits_nor_a_files_fence() {
    let _env = lock_env();
    let world = World::start("nofiles", vec![Script::Text("nothing to change".into())]);
    std::fs::write(world.worktree.join("notes.txt"), "412 passed\n").unwrap();
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "say it");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    assert!(!content.contains("letibot-files"), "{content}");
}

/// The blob a daemon wrote for `id` in this world's blob store.
fn spill_file(world: &World, id: &str) -> Option<std::path::PathBuf> {
    let path = world
        .dir
        .path()
        .join("data/letibot/blobs")
        .join(id.get(..2)?)
        .join(id);
    path.is_file().then_some(path)
}

/// One completion that reads a file of a hundred long lines, and the fence it streamed.
fn read_a_large_file(world: &World, addr: SocketAddr, call_id: &str) -> Value {
    let big: String = (1..=100)
        .map(|_| format!("{}\n", "x".repeat(100)))
        .collect();
    std::fs::write(world.worktree.join("big.txt"), big).unwrap();
    expose(world);
    let model = model_id(world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "read the big file"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    assert!(content.contains("done-marker"), "{content}");
    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    assert_eq!(tool["id"], call_id, "{tool}");
    tool
}

/// A tool fence is a PREVIEW. It carries the arguments the model sent and the front of the
/// output, each bounded, and says how big each one was whole.
#[test]
fn a_tool_fence_is_a_preview_of_what_the_tool_route_holds() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_preview",
                "function": { "name": "read", "arguments": "{\"path\":\"big.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("preview", script);
    let addr = start_server(&world);
    let tool = read_a_large_file(&world, addr, "call_read_preview");
    assert_eq!(
        tool["version"], 1,
        "the fence says which shape it is: {tool}"
    );
    assert_eq!(
        tool["args"],
        json!({"path": "big.txt"}),
        "the fence carries the arguments the model sent, as the object they are"
    );
    assert_eq!(tool["args_bytes"], 18, "{tool}");
    assert_eq!(tool["args_truncated"], false, "{tool}");
    let preview = tool["output"].as_str().expect("a bounded output");
    assert!(
        preview.ends_with("… truncated"),
        "the bound says so: {preview}"
    );
    let whole = tool["output_bytes"]
        .as_u64()
        .expect("the whole output's size");
    assert!(
        whole as usize > preview.len(),
        "the preview is smaller than what it previews: {whole} vs {}",
        preview.len()
    );
    assert_eq!(tool["output_truncated"], true, "{tool}");
    assert!(
        tool.get("spill").is_none(),
        "nothing spilled, so there is no locator to name: {tool}"
    );
}

/// The whole arguments and the whole output are one owner-only route away, and the route's
/// `output` is what the fence's `output_bytes` counted.
#[test]
fn the_tool_route_answers_the_whole_arguments_and_the_whole_output() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_whole",
                "function": { "name": "read", "arguments": "{\"path\":\"big.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("whole", script);
    let addr = start_server(&world);
    let tool = read_a_large_file(&world, addr, "call_read_whole");
    let whole = tool["output_bytes"].as_u64().expect("a size");
    let preview = tool["output"].as_str().expect("a preview");
    let model = model_id(&world);
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/tool/call_read_whole"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let full: Value = serde_json::from_str(&body).expect("the route answers JSON");
    assert_eq!(full["id"], "call_read_whole", "{full}");
    assert_eq!(full["name"], "read", "{full}");
    assert_eq!(full["outcome"], "ok", "{full}");
    assert_eq!(full["args"], tool["args"], "the same args, unbounded");
    assert_eq!(full["args_bytes"], tool["args_bytes"], "{full}");
    assert_eq!(full["args_truncated"], false, "{full}");
    assert_eq!(full["full"], true, "the row holds the whole output: {full}");
    assert!(full.get("spill").is_none(), "{full}");
    let output = full["output"].as_str().expect("the whole output");
    assert_eq!(
        output.len() as u64,
        whole,
        "the route's output is exactly what `output_bytes` counted"
    );
    assert!(
        output.starts_with(preview.trim_end_matches("\n… truncated")),
        "the fence's preview is the front of the whole output"
    );
}

/// A spilled tool result is a seam in the row and a file in the project's spill directory. The
/// fence names the locator; the route reads that file and answers the whole output - and says so
/// when the file is gone rather than passing the seam off as everything there was.
#[test]
fn the_tool_route_reads_a_spilled_output_from_the_spill_store() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_spilled",
                "function": { "name": "read", "arguments": "{\"path\":\"big.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    // A cap small enough that a 10 KB read result goes to the spill store instead of the row.
    let world = World::start_with_spill_cap("spilled", script, 600);
    let addr = start_server(&world);
    let tool = read_a_large_file(&world, addr, "call_read_spilled");
    let hash = tool["spill"]
        .as_str()
        .expect("the fence names the spill locator");
    assert_eq!(hash.len(), 64, "the locator is the spill's blob id: {hash}");
    assert!(
        hash.chars().all(|c| c.is_ascii_hexdigit()),
        "not a path: {hash}"
    );
    assert_eq!(tool["output_truncated"], true, "{tool}");
    let whole = tool["output_bytes"]
        .as_u64()
        .expect("the whole output's size");
    let seam = tool["output"].as_str().expect("the row's own text");
    assert!(seam.len() < whole as usize, "{seam}");
    let file = spill_file(&world, hash).expect("the spill landed in the blob store");

    let model = model_id(&world);
    let route = format!("/v1/sessions/{model}/tool/call_read_spilled");
    let (status, body) = call(addr, "GET", &route, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let full: Value = serde_json::from_str(&body).expect("the route answers JSON");
    assert_eq!(full["full"], true, "the spill store answered: {full}");
    assert_eq!(full["spill"], hash, "{full}");
    let output = full["output"].as_str().expect("the whole output");
    assert_eq!(output.len() as u64, whole, "the whole file, not the seam");
    assert!(
        !output.contains("read_blob id="),
        "the seam is the row's shorthand, not the answer"
    );

    // The eviction a spill store does sooner or later: the locator outlives the file.
    std::fs::remove_file(&file).expect("the spill file goes");
    let (status, body) = call(addr, "GET", &route, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let gone: Value = serde_json::from_str(&body).expect("the route answers JSON");
    assert_eq!(
        gone["full"], false,
        "the route says it could not complete: {gone}"
    );
    assert_eq!(gone["spill"], hash, "{gone}");
    assert_eq!(gone["output_bytes"], whole, "the size the seam still names");
    assert_eq!(
        gone["output"], seam,
        "what the row holds is what it answers with"
    );
    assert_golden(
        "tool-missing-spill-200.json",
        &normalise(&reply(200, &body), &volatile(&world)),
    );
}

/// Arguments longer than the fence's bound travel as bounded TEXT, never as half an object; the
/// route answers the whole of them, parsed.
#[test]
fn arguments_over_the_fence_bound_travel_bounded_and_come_whole_from_the_route() {
    let _env = lock_env();
    let long_path = "a".repeat(head_api::TOOL_ARGS_LIMIT * 2);
    let raw = json!({ "path": long_path }).to_string();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_far",
                "function": { "name": "read", "arguments": raw },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("bigargs", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "read a file with an impossible name"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    let tool = fence_json(&content, "tool").expect("a letibot-tool fence");
    assert_eq!(tool["args_bytes"], raw.len() as u64, "{tool}");
    assert_eq!(tool["args_truncated"], true, "{tool}");
    let bounded = tool["args"]
        .as_str()
        .expect("a cut call is text, not half an object");
    assert!(
        bounded.chars().count() <= head_api::TOOL_ARGS_LIMIT + 20,
        "the arguments are bounded too, got {} chars",
        bounded.chars().count()
    );
    assert!(bounded.ends_with("… truncated"), "{bounded}");

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/tool/call_read_far"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let full: Value = serde_json::from_str(&body).expect("the route answers JSON");
    assert_eq!(full["args"]["path"].as_str(), Some(long_path.as_str()));
    assert_eq!(full["args_bytes"], raw.len() as u64, "{full}");
    assert_eq!(
        full["args_truncated"], false,
        "whole arguments are never marked cut"
    );
}

/// The three ways the route says no: a call this session does not hold, a token that is not the
/// owner, and a model nobody exposed.
#[test]
fn the_tool_route_says_no_to_another_call_and_to_anyone_but_the_owner() {
    let _env = lock_env();
    let script = vec![
        Script::Chunks(vec![
            json!({"choices":[{"delta":{"tool_calls":[{
                "index": 0,
                "id": "call_read_mine",
                "function": { "name": "read", "arguments": "{\"path\":\"big.txt\"}" },
            }]}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
        ]),
        Script::Text("done-marker".into()),
    ];
    let world = World::start("nosuch", script);
    let addr = start_server(&world);
    read_a_large_file(&world, addr, "call_read_mine");
    let model = model_id(&world);

    // A call id from another session's turn is not this session's to hand out.
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/tool/call_read_elses"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "no_call",
        "the id is not one this session holds: {body}"
    );
    assert_golden(
        "tool-404-no-call.json",
        &normalise(&reply(404, &body), &volatile(&world)),
    );

    // The route is under `/v1/sessions/`, so the owner gate answers before it is reached.
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/tool/call_read_mine"),
        Some(TOKEN_B),
        None,
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "not_owner",
        "{body}"
    );

    let (status, body) = call(
        addr,
        "GET",
        "/v1/sessions/nobody@host/tool/call_read_mine",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "no_session",
        "{body}"
    );
}

#[test]
fn the_first_delta_reaches_the_client_before_the_turn_ends() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "first-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"finished-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("ttft", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let started = std::time::Instant::now();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "first-marker");
    let elapsed = started.elapsed();
    assert!(head.contains("first-marker"), "{head}");
    assert!(
        elapsed < Duration::from_secs(5),
        "the first delta took {elapsed:?}: the stream is buffered until the turn ends"
    );
    gate.release();
    let tail = read_until(&mut stream, "finished-marker");
    assert!(tail.contains("finished-marker"), "{tail}");
}

#[test]
fn a_client_disconnect_mid_turn_leaves_the_turn_running() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "first-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"finished-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("disconnect", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "first-marker");
    assert!(head.contains("first-marker"), "{head}");
    // The phone drops the connection mid-turn.
    drop(stream);
    gate.release();
    // The turn carries on to its end: the answer's row is on the record.
    let hub = world.registry.get(&world.session).expect("the hub");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let answered = hub.snapshot().items.iter().any(|i| {
            matches!(
                &i.item,
                Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                    if text.contains("finished-marker")
            )
        });
        if answered {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the turn did not finish after the client left: {:?}",
            hub.snapshot().items
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let running = |snap: &letibot_sessionlog::view::Snapshot| {
        snap.turn.as_ref().is_some_and(|t| t.state.is_running())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while running(&hub.snapshot()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let snap = hub.snapshot();
    assert!(
        !running(&snap),
        "the turn ended on its own, not interrupted: {:?}",
        snap.turn
    );
    assert!(
        snap.turn.as_ref().is_some_and(|t| matches!(
            &t.state,
            letibot_sessionlog::view::TurnState::Finished { .. }
        )),
        "the turn finished naturally after the client left: {:?}",
        snap.turn
    );
}

#[test]
fn a_message_that_is_stop_interrupts_the_running_turn() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "working-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"never-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("stop", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "working-marker");
    assert!(head.contains("working-marker"), "{head}");

    let (status, said) = chat(addr, &model, "/stop");
    assert_eq!(status, 200, "{said}");
    assert!(
        streamed_content(&sse_chunks(&said)).contains("stopped"),
        "{said}"
    );

    let hub = world.registry.get(&world.session).expect("the hub");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let snap = hub.snapshot();
        let still_running = snap.turn.as_ref().is_some_and(|t| t.state.is_running());
        if !still_running {
            assert!(
                snap.turn.as_ref().is_some_and(|t| matches!(
                    &t.state,
                    letibot_sessionlog::view::TurnState::Interrupted { .. }
                        | letibot_sessionlog::view::TurnState::Failed { .. }
                )),
                "the turn ended for some other reason: {:?}",
                snap.turn
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the running turn was not interrupted by /stop: {:?}",
            snap.turn
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    gate.release();
    let never = hub.snapshot().items.iter().any(|i| {
        matches!(
            &i.item,
            Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                if text.contains("never-marker")
        )
    });
    assert!(!never, "the interrupted turn produced the held answer");
}

/// `POST /v1/sessions/<model>/interrupt`, by the id a chat addresses.
fn interrupt(addr: SocketAddr, token: &str, model: &str) -> (u16, String) {
    call(
        addr,
        "POST",
        &format!("/v1/sessions/{model}/interrupt"),
        Some(token),
        None,
    )
}

fn turn_state(hub: &letibot_sessionlog::hub::Hub) -> Option<letibot_sessionlog::view::TurnState> {
    hub.snapshot().turn.map(|t| t.state)
}

/// The Stop button: the route sends the interrupt a `/stop` message does, any token that may
/// chat may call it, and the completion following that turn ends with one `_Stopped._` line.
#[test]
fn the_interrupt_route_stops_the_turn_a_completion_is_following() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "working-marker".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"never-marker"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("interrupt", script);
    expose(&world);
    let addr = start_server_shared(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "working-marker");
    assert!(head.contains("working-marker"), "{head}");

    // The phone's token is not an owner line, and stopping is not an owner's alone.
    let (status, said) = interrupt(addr, TOKEN_B, &model);
    assert_eq!(status, 202, "{said}");
    let v: Value = serde_json::from_str(&said).unwrap_or_else(|e| panic!("{e}: {said}"));
    assert_eq!(v["interrupting"], true, "{said}");
    let hub = world.registry.get(&world.session).expect("the hub");
    // The engine's interrupt: `TurnInterrupted`, then a `steering_urgent` failure - as for `/stop`.
    assert!(
        matches!(
            turn_state(&hub),
            Some(
                letibot_sessionlog::view::TurnState::Interrupted { .. }
                    | letibot_sessionlog::view::TurnState::Failed { .. }
            )
        ),
        "the 202 came before the turn reported its interrupt: {:?}",
        turn_state(&hub)
    );
    assert_eq!(
        v["turn_id"].as_str(),
        hub.snapshot().turn.as_ref().map(|t| t.turn_id.as_str()),
        "the id is the interrupted turn's: {said}"
    );
    assert_golden(
        "interrupt-202.json",
        &normalise(&reply(status, &said), &volatile(&world)),
    );

    // The stream that was following the turn ends on one short line.
    let mut rest = Vec::new();
    stream
        .read_to_end(&mut rest)
        .expect("the rest of the stream");
    let all = format!("{head}{}", String::from_utf8_lossy(&rest));
    let (_, sse) = all
        .split_once("\r\n\r\n")
        .expect("the headers, then the stream");
    let chunks = sse_chunks(sse);
    let last_delta = chunks
        .iter()
        .rev()
        .find_map(|c| delta_field(c, "content"))
        .expect("a last content delta");
    assert_eq!(last_delta, "\n\n_Stopped._", "{sse}");
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{sse}"
    );
    assert!(sse.ends_with("data: [DONE]\n\n"), "{sse}");
    assert!(!sse.contains("never-marker"), "{sse}");
    assert_golden(
        "completion-interrupted.sse",
        &normalise(sse, &volatile(&world)),
    );

    gate.release();
    std::thread::sleep(Duration::from_millis(300));
    let never = hub.snapshot().items.iter().any(|i| {
        matches!(
            &i.item,
            Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                if text.contains("never-marker")
        )
    });
    assert!(!never, "the interrupted turn produced the held answer");
}

/// Idle is `200 {"interrupting":false}` by the model id or the session id; an unknown model is
/// `404`; the route is a POST.
#[test]
fn the_interrupt_route_answers_idle_and_404() {
    let _env = lock_env();
    let world = World::start("idle", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server_shared(&world);
    let model = model_id(&world);
    let (status, body) = interrupt(addr, TOKEN_B, &world.session);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, r#"{"interrupting":false}"#, "{body}");
    assert_golden(
        "interrupt-200-idle.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    // A client that encodes the `@` still names the session.
    let encoded = model.replace('@', "%40");
    let (status, body) = interrupt(addr, TOKEN_A, &encoded);
    assert_eq!(status, 200, "{encoded}: {body}");
    assert_eq!(body, r#"{"interrupting":false}"#, "{body}");

    let (status, body) = interrupt(addr, TOKEN_A, "nobody@testbox");
    assert_eq!(status, 404, "{body}");
    assert_golden(
        "interrupt-404.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/interrupt"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 405, "{body}");
}

/// A token without the owner bit reaches only the sessions its line shares: the rest are not
/// listed, and every route that names one answers as for a session that does not exist.
#[test]
fn a_line_without_owner_reaches_only_its_shared_sessions() {
    let _env = lock_env();
    let world = World::start("scoped", vec![Script::Text("ok".into())]);
    expose(&world);
    let model = model_id(&world);
    let listed = |addr: SocketAddr| {
        let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_B), None);
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["data"].as_array().unwrap().len()
    };

    let addr = start_server(&world);
    assert_eq!(listed(addr), 0, "an unshared session is not listed");
    let chat_body = json!({
        "model": model,
        "stream": false,
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_B), Some(&chat_body));
    assert_eq!(status, 404, "chat: {body}");
    let (status, body) = call(
        addr,
        "GET",
        &format!("{PATH_CARDS}?model={model}"),
        Some(TOKEN_B),
        None,
    );
    assert_eq!(status, 404, "cards: {body}");
    let (status, body) = answer_card_as(addr, TOKEN_B, &model, "adj-1", json!({"choice": 1}));
    assert_eq!(status, 404, "answer: {body}");
    let (status, body) = call(
        addr,
        "POST",
        "/v1/cards/secret",
        Some(TOKEN_B),
        Some(&json!({"model": model, "req_id": "adj-1", "refuse": true}).to_string()),
    );
    assert_eq!(status, 404, "secret: {body}");
    let (status, body) = interrupt(addr, TOKEN_B, &model);
    assert_eq!(status, 404, "interrupt: {body}");
    // The owner still reaches it.
    let (status, body) = interrupt(addr, TOKEN_A, &model);
    assert_eq!(status, 200, "{body}");

    let addr = start_server_shared(&world);
    assert_eq!(listed(addr), 1, "a shared session is listed");
    let (status, body) = call(
        addr,
        "GET",
        &format!("{PATH_CARDS}?model={model}"),
        Some(TOKEN_B),
        None,
    );
    assert_eq!(status, 200, "cards: {body}");
    let (status, body) = interrupt(addr, TOKEN_B, &model);
    assert_eq!(status, 200, "interrupt: {body}");
}

#[test]
fn a_card_streams_numbered_options_and_the_cards_api_answers_it() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_ask_1".into(),
            name: "ask_user_question".into(),
            arguments: json!({
                "question": "which database should the migration target?",
                "options": ["postgres", "sqlite"],
                "because": "the schema depends on it",
            }),
        },
        Script::Text("using-sqlite-marker".into()),
        Script::ToolCall {
            id: "call_ask_2".into(),
            name: "ask_user_question".into(),
            arguments: json!({
                "question": "pick a name",
                "options": ["alpha", "beta"],
            }),
        },
        Script::Text("custom-answer-marker".into()),
    ];
    let world = World::start("card", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);

    // First turn raises a question card: the stream shows numbered options and ends.
    let (status, first) = chat(addr, &model, "start a question");
    assert_eq!(status, 200, "{first}");
    let content = streamed_content(&sse_chunks(&first));
    assert!(content.contains("which database"), "{content}");
    assert!(content.contains("1. postgres"), "{content}");
    assert!(content.contains("2. sqlite"), "{content}");
    assert!(content.contains("Reply…"), "{content}");
    let card = fence_json(&content, "card").expect("a letibot-card fence");
    assert_eq!(card["version"], 1, "{card}");
    assert_eq!(card["kind"], "question", "{card}");
    assert_eq!(card["title"], "The session asks a question", "{card}");
    assert_eq!(
        card["body"], "which database should the migration target?",
        "{card}"
    );
    assert_eq!(card["because"], "the schema depends on it", "{card}");
    assert_eq!(card["settled"], false, "{card}");
    assert_eq!(card["reply"], true, "{card}");
    assert_eq!(card["free_text"], true, "{card}");
    assert_eq!(card["options"][0]["number"], 1, "{card}");
    assert_eq!(card["options"][0]["label"], "postgres", "{card}");
    assert_eq!(card["options"][1]["label"], "sqlite", "{card}");
    assert_eq!(card["options"][0]["disabled"], false, "{card}");
    assert!(
        content.find("```letibot-card").unwrap()
            < content.find("**The session asks a question**").unwrap(),
        "the contract fence comes before the markdown fallback: {content}"
    );
    assert!(first.contains("data: [DONE]"), "{first}");
    // This stream is the contract the LibreChat staging mock replays: the card in ONE
    // content delta, then `stop` and `[DONE]` - nothing after the card.
    assert_golden(
        "completion-own-question.sse",
        &normalise(&first, &volatile(&world)),
    );

    // The card is listed by the card API, and the choice answers it there - a chat
    // message is always a prompt, never an answer guessed from its text.
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let list = listed["cards"].as_array().expect("cards");
    assert_eq!(list.len(), 1, "{listed}");
    let req_id = list[0]["req_id"].as_str().expect("a req id").to_string();
    assert!(req_id.starts_with("q-"), "{req_id}");
    assert_eq!(list[0]["kind"], "question", "{listed}");
    assert_eq!(list[0]["free_reply"], true, "{listed}");
    assert_eq!(list[0]["choices"][1]["index"], 2, "{listed}");
    assert_eq!(list[0]["choices"][1]["label"], "sqlite", "{listed}");

    let (status, answered) = answer_card(addr, &model, &req_id, json!({"choice": 2}));
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["answered"], true, "{answered}");
    wait_until("the tool's result reached a second round", || {
        world.fake.requests().len() == 2
    });
    assert!(
        world.fake.requests()[1].contains("sqlite"),
        "the choice reached the model: {}",
        world.fake.requests()[1]
    );
    wait_until("the answered turn continued", || {
        assistant_said(&world, "using-sqlite-marker")
    });
    // The same card again is stale.
    let (status, stale) = answer_card(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["error"], "stale", "{stale}");
    assert_eq!(stale["code"], "card_expired", "{stale}");

    // A second card, answered with free text through the card API: the Reply… row.
    let (status, third) = chat(addr, &model, "ask again");
    assert_eq!(status, 200, "{third}");
    let content = streamed_content(&sse_chunks(&third));
    assert!(content.contains("1. alpha"), "{content}");
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let list = listed["cards"].as_array().expect("cards");
    assert_eq!(list.len(), 1, "{listed}");
    let req_id = list[0]["req_id"].as_str().expect("a req id").to_string();
    let (status, answered) = answer_card(
        addr,
        &model,
        &req_id,
        json!({"text": "neither, call it gamma"}),
    );
    assert_eq!(status, 200, "{answered}");
    wait_until("the reply reached the model", || {
        world.fake.requests().len() == 4
    });
    assert!(
        world.fake.requests()[3].contains("neither, call it gamma"),
        "Reply… reached the model as the person's own words: {}",
        world.fake.requests()[3]
    );
    wait_until("the second card's turn continued", || {
        assistant_said(&world, "custom-answer-marker")
    });
}

#[test]
fn allow_always_is_listed_and_answered_with_a_rule() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_write_1".into(),
            name: "write".into(),
            arguments: json!({"path": "out.txt", "content": "hello\n"}),
        },
        Script::ToolCall {
            id: "call_write_2".into(),
            name: "write".into(),
            arguments: json!({"path": "other.txt", "content": "hello\n"}),
        },
        Script::Text("after-answer-marker".into()),
    ];
    let world = World::start("always", script);
    expose(&world);
    let addr = start_server_shared(&world);
    let model = model_id(&world);

    let (status, first) = chat(addr, &model, "write the file");
    assert_eq!(status, 200, "{first}");
    let card = streamed_content(&sse_chunks(&first));
    assert!(card.contains("Always allow"), "{card}");
    assert!(
        !card.contains("only answerable from a TUI head"),
        "an own card's allow_always is a normal choice here: {card}"
    );
    let fence = fence_json(&card, "card").expect("a letibot-card fence");
    assert_eq!(fence["kind"], "permission", "{fence}");
    assert_eq!(fence["title"], "The session needs permission", "{fence}");
    assert_eq!(fence["free_text"], false, "{fence}");
    assert_eq!(fence["reply"], false, "{fence}");
    assert_eq!(fence["options"][0]["option_id"], "allow_once", "{fence}");
    assert_eq!(fence["options"][1]["option_id"], "allow_always", "{fence}");
    assert_eq!(fence["options"][1]["disabled"], false, "{fence}");
    assert_eq!(fence["options"][1]["rule"], "out.txt", "{fence}");
    assert_eq!(fence["options"][2]["option_id"], "deny", "{fence}");
    assert_eq!(fence["options"][2]["kind"], "reject_once", "{fence}");
    assert_eq!(fence["options"][2]["disabled"], false, "{fence}");
    let n = option_number_for(&card, "Always allow").expect("the always-allow option is numbered");
    assert_eq!(n, 2, "the rung keeps its own number: {card}");
    assert_eq!(
        world.fake.requests().len(),
        1,
        "the permission card is up and the model has not run a second round"
    );

    // The card API lists the permission card's allow_always as a normal choice carrying its
    // default rule, and an own card no longer carries `allow_always_hidden`.
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let list = listed["cards"].as_array().expect("cards");
    assert_eq!(list.len(), 1, "{listed}");
    let req_id = list[0]["req_id"].as_str().expect("a req id").to_string();
    assert!(req_id.starts_with("adj-"), "{req_id}");
    assert_eq!(list[0]["kind"], "permission", "{listed}");
    assert_eq!(list[0]["free_reply"], false, "{listed}");
    assert!(list[0].get("allow_always_hidden").is_none(), "{listed}");
    let choices = list[0]["choices"].as_array().expect("choices");
    let labels: Vec<&str> = choices
        .iter()
        .map(|c| c["label"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        labels,
        vec![
            "Allow this one",
            "Always allow `out.txt` (written to ~/.config/letibot/permission.json)",
            "Deny",
            "Deny, and tell the model why",
        ],
        "{listed}"
    );
    assert_eq!(choices[1]["index"], 2, "{listed}");
    assert_eq!(choices[1]["kind"], "allow_always", "{listed}");
    assert_eq!(choices[1]["rule"], "out.txt", "{listed}");
    assert_eq!(choices[2]["index"], 3, "{listed}");
    assert_eq!(choices[3]["index"], 4, "{listed}");

    // A pattern on any other choice is refused by name and leaves the card open.
    let (status, body) = answer_card_raw(
        addr,
        &model,
        &req_id,
        json!({"choice": 1, "pattern": "out.txt"}),
    );
    assert_eq!(status, 400, "{body}");
    assert_golden(
        "cards-answer-pattern-400.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    assert_eq!(
        world.fake.requests().len(),
        1,
        "a refused pattern answered nothing"
    );

    // A token without the owner bit may not grant beyond the call, nor type a rule.
    for extra in [
        json!({"choice": 2}),
        json!({"choice": 2, "pattern": "out.txt"}),
        json!({"choice": 1, "pattern": "*"}),
    ] {
        let (status, body) = answer_card_as(addr, TOKEN_B, &model, &req_id, extra.clone());
        assert_eq!(status, 403, "{extra}: {body}");
        assert!(body.contains("not_owner"), "{body}");
    }
    assert_eq!(
        world.fake.requests().len(),
        1,
        "the refused answers answered nothing"
    );

    // allow_always on the own card answers it with the owner's trimmed pattern, however wide,
    // which becomes the rule.
    let (status, body) = answer_card_raw(
        addr,
        &model,
        &req_id,
        json!({"choice": 2, "pattern": "  out*.txt  "}),
    );
    assert_eq!(status, 200, "{body}");
    assert_golden(
        "cards-answer-always-200.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    let permission = world.dir.path().join("config/letibot/permission.json");
    wait_until("the rule was written", || permission.exists());
    let rules = std::fs::read_to_string(&permission).expect("the permission file");
    assert!(
        rules.contains("\"out*.txt\""),
        "the trimmed pattern became the rule: {rules}"
    );

    // The turn runs on to a second permission card; an absent pattern writes the default rule.
    let mut second_id = String::new();
    wait_until("a second permission card", || {
        let (status, listed) = cards_of(addr, &model);
        if status != 200 {
            return false;
        }
        let Some(card) = listed["cards"].as_array().and_then(|cards| {
            cards
                .iter()
                .find(|c| c["req_id"].as_str() != Some(req_id.as_str()))
        }) else {
            return false;
        };
        second_id = card["req_id"].as_str().unwrap_or_default().to_string();
        true
    });
    // An answer sent past head-api as a chat head, saying nothing about an owner, cannot widen
    // the rule: the call runs and no rule is written for it.
    {
        use letibot_sessionlog::client::HeadClient;
        let (mut forged, _hello, _reader) = HeadClient::attach(
            &world.socket,
            &world.session,
            0,
            letibot_sessionlog::peer::CHAT_HEAD_KIND,
            "librechat:kid",
            Caps::default(),
        )
        .expect("a chat head attaches");
        forged
            .answer_with(&second_id, "allow_always", Some("*"), None)
            .expect("the answer is sent");
        wait_until("the granted turn continues", || {
            assistant_said(&world, "after-answer-marker")
        });
    }
    let rules = std::fs::read_to_string(&permission).expect("the permission file");
    assert!(
        !rules.contains("\"*\"") && !rules.contains("other.txt"),
        "a bounded wide glob wrote no rule: {rules}"
    );
}

#[test]
fn remote_control_toggle_persists_across_a_daemon_restart() {
    use letibot_sessionlog::client::HeadClient;

    let _env = lock_env();
    let mut world = World::start("toggle", vec![Script::Text("ok".into())]);

    // Wait until the daemon has opened the session and published its settings rows.
    let (mut client, _hello, mut reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "remote",
        "test-head",
        Caps::default(),
    )
    .expect("attach");
    client.settings().expect("ask for settings");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut opened = false;
    while std::time::Instant::now() < deadline {
        if let Ok(ServerFrame::Settings { rows }) = reader.read::<ServerFrame>()
            && rows
                .iter()
                .any(|r| r.key == letibot_sessionlog::protocol::REMOTE_CONTROL_KEY)
        {
            opened = true;
            break;
        }
    }
    assert!(opened, "the daemon published its settings rows");

    // A head types `/remote-control on`, through the daemon's own slash door.
    client.slash(0, "remote-control on").expect("slash frame");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let on = Store::open(&world.store_path)
            .and_then(|s| s.remote_control(&world.session))
            .unwrap_or(false);
        if on {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the slash did not persist remote_control on the session row"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // Bare `/remote-control` toggles it: off, then on again.
    for want in [false, true] {
        client.slash(0, "remote-control").expect("toggle frame");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let now = Store::open(&world.store_path)
                .and_then(|s| s.remote_control(&world.session))
                .unwrap_or(false);
            if now == want {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "bare `/remote-control` did not toggle the row to {want}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    drop(client);

    // A fresh daemon over the same store opens the session with the flag still on, and the
    // settings row a head draws the status mark from says so.
    world.restart();
    let (mut client, _hello, mut reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "remote",
        "test-head",
        Caps::default(),
    )
    .expect("attach after restart");
    client.settings().expect("ask for settings");
    let mut on_row = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Settings { rows }) => {
                if rows.iter().any(|r| {
                    r.key == letibot_sessionlog::protocol::REMOTE_CONTROL_KEY && r.value == "on"
                }) {
                    on_row = true;
                    break;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(
        on_row,
        "after the restart the session's settings row still says remote_control on"
    );
}

// ---------------------------------------------------------------------------
// A card raised while no completion request is attached reaches LibreChat
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicU16, Ordering};

#[derive(Debug, Clone)]
struct Captured {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
    /// The bytes as posted: a golden is the real output, not a re-serialisation.
    raw: String,
}

/// The LibreChat side's stub: records every notify POST and answers the status set on it.
struct NotifyStub {
    url: String,
    seen: Arc<Mutex<Vec<Captured>>>,
}

impl NotifyStub {
    fn start() -> NotifyStub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(AtomicU16::new(200));
        let (rec, st) = (seen.clone(), status.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let (first, headers, body) = read_http(&mut stream);
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let parsed = serde_json::from_str(&body).unwrap_or(Value::Null);
                rec.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Captured {
                        method,
                        path,
                        headers,
                        raw: body.clone(),
                        body: parsed,
                    });
                let code = st.load(Ordering::SeqCst);
                let payload = r#"{"ok":true}"#;
                let answer = format!(
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = stream.write_all(answer.as_bytes());
                let _ = stream.flush();
            }
        });
        NotifyStub {
            url: format!("http://127.0.0.1:{port}/api/letibot/notify"),
            seen,
        }
    }

    fn seen(&self) -> Vec<Captured> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn read_http(s: &mut TcpStream) -> (String, Vec<(String, String)>, String) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let mut head: Option<(usize, String)> = None;
    let mut want = 0usize;
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if head.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let text = String::from_utf8_lossy(&acc[..at]).into_owned();
            want = text
                .lines()
                .find_map(|l| {
                    let (n, v) = l.split_once(':')?;
                    n.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            head = Some((at, text));
        }
        if let Some((at, _)) = &head
            && acc.len() - (at + 4) >= want
        {
            break;
        }
        if acc.len() > (1 << 20) {
            break;
        }
    }
    let Some((at, text)) = head else {
        return (
            String::from_utf8_lossy(&acc).into_owned(),
            Vec::new(),
            String::new(),
        );
    };
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
        })
        .collect();
    let body = String::from_utf8_lossy(&acc[at + 4..]).into_owned();
    (first, headers, body)
}

fn chmod600(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let _ = path;
}

/// Starts head-api notifying `stub`, with the given token file contents and secret.
fn start_server_notifying(
    world: &World,
    stub: &NotifyStub,
    tokens_text: &str,
    secret: &str,
) -> SocketAddr {
    start_server_notifying_with(world, stub, tokens_text, secret, None)
}

/// [`start_server_notifying`], naming a board question's seat through `roster` when it has one.
fn start_server_notifying_with(
    world: &World,
    stub: &NotifyStub,
    tokens_text: &str,
    secret: &str,
    roster: Option<Arc<dyn head_api::SeatRoster>>,
) -> SocketAddr {
    let tokens_path = world.dir.path().join("tokens");
    std::fs::write(&tokens_path, tokens_text).unwrap();
    chmod600(&tokens_path);
    let tokens = head_api::read_tokens(&tokens_path).expect("tokens");
    let secret_path = world.dir.path().join("notify.token");
    std::fs::write(&secret_path, format!("{secret}\n")).unwrap();
    chmod600(&secret_path);
    let secret_read = head_api::read_notify_token(&secret_path).expect("the notify secret");
    let notify = head_api::Notifier::new(&stub.url, &secret_read)
        .expect("a notify url")
        .with_backoff(Duration::from_millis(20));
    let server = head_api::Server::new(
        tokens,
        world.store_path.clone(),
        world.rundir.clone(),
        HOST.into(),
    )
    .with_notify(notify);
    let server = match roster {
        Some(r) => server.with_seat_roster(r),
        None => server,
    };
    let server = Arc::new(server);
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    let stop = server.clone();
    world.on_drop(move || stop.stop(addr));
    std::thread::spawn(move || head_api::serve(listener, server));
    addr
}

/// The model id `/v1/models` names this session by right now (it changes when the session titles).
fn current_model_id(world: &World) -> String {
    head_api::exposed(&world.store_path, &world.rundir, HOST)
        .expect("the exposed rows")
        .into_iter()
        .find(|r| r.session_id == world.session)
        .map(|r| r.model_id)
        .expect("the session is exposed")
}

/// The volatile facts of one run, for the goldens: the session's id, and its title where
/// the output carries one (the notify payloads do).
fn volatile(world: &World) -> Volatile {
    Volatile {
        session: world.session.clone(),
        title: String::new(),
        workspace: world.worktree(),
    }
}

fn volatile_titled(world: &World) -> Volatile {
    Volatile {
        session: world.session.clone(),
        title: current_model_id(world)
            .split('@')
            .next()
            .unwrap_or_default()
            .to_string(),
        workspace: world.worktree(),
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

fn ask_tool_call() -> Script {
    Script::ToolCall {
        id: "call_ask_notify".into(),
        name: "ask_user_question".into(),
        arguments: json!({
            "question": "which database should the migration target?",
            "options": ["postgres", "sqlite"],
            "because": "the schema depends on it",
        }),
    }
}

#[test]
fn a_card_raised_with_no_completion_attached_is_notified_once() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;

    let _env = lock_env();
    let world = World::start(
        "notify1",
        vec![ask_tool_call(), Script::Text("after".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let secret = "notify-secret-one";
    start_server_notifying(&world, &stub, &format!("alice {TOKEN_A} owner\n"), secret);
    wait_until("the watch head attaches", || watch_attached(&world));

    // The turn is driven by a TUI head: no completion request is attached to the session.
    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");

    wait_until("one notify POST", || stub.seen().len() == 1);
    let got = stub.seen().remove(0);
    assert_eq!(got.method, "POST");
    assert_eq!(got.path, "/api/letibot/notify");
    assert_eq!(got.body["type"], "card", "{}", got.body);
    assert_eq!(got.body["label"], "alice", "{}", got.body);
    assert_eq!(
        got.body["session_id"],
        world.session.as_str(),
        "{}",
        got.body
    );
    let current = current_model_id(&world);
    assert_eq!(got.body["model_id"], current.as_str(), "{}", got.body);
    assert_eq!(
        got.body["title"],
        current.split('@').next().unwrap_or_default(),
        "{}",
        got.body
    );
    assert!(
        got.body["decision_id"]
            .as_str()
            .is_some_and(|d| !d.is_empty()),
        "{}",
        got.body
    );
    let markdown = got.body["markdown"].as_str().expect("card markdown");
    assert!(
        markdown.contains("**The session asks a question**")
            && markdown.contains("1. postgres")
            && markdown.contains("2. sqlite")
            && markdown.contains("Reply…"),
        "the card markdown is the completion stream's own: {markdown}"
    );
    let card = fence_json(markdown, "card").expect("a letibot-card fence in the notice");
    assert_eq!(card["kind"], "question", "{card}");
    assert_eq!(card["options"][0]["label"], "postgres", "{card}");
    assert_eq!(card["settled"], false, "{card}");
    let auth = got
        .headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    assert_eq!(auth, format!("Bearer {secret}"));
    assert!(
        !got.body.to_string().contains(secret),
        "the shared secret travels only in the Authorization header"
    );

    // The same decision seen by a fresh watch (exposure toggled off and on) is not announced again.
    Store::open(&world.store_path)
        .unwrap()
        .set_remote_control(&world.session, false)
        .unwrap();
    wait_until("the watch detaches", || !watch_attached(&world));
    Store::open(&world.store_path)
        .unwrap()
        .set_remote_control(&world.session, true)
        .unwrap();
    wait_until("the watch reattaches", || watch_attached(&world));
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        stub.seen().len(),
        1,
        "one decision is announced once: {:?}",
        stub.seen()
    );
}

#[test]
fn a_card_delivered_by_a_completion_request_is_not_notified() {
    let _env = lock_env();
    let world = World::start(
        "attach",
        vec![ask_tool_call(), Script::Text("using-sqlite-marker".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\n"),
        "notify-secret-two",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    let (status, first) = chat(addr, &model_id(&world), "start a question");
    assert_eq!(status, 200, "{first}");
    let content = streamed_content(&sse_chunks(&first));
    assert!(content.contains("1. postgres"), "{content}");
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        stub.seen().is_empty(),
        "the attached completion request delivered the card, so nothing is posted: {:?}",
        stub.seen()
    );
}

#[test]
fn a_card_answered_at_a_tui_head_sends_a_resolved_notice() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;
    use letibot_sessionlog::question::QuestionAnswer;

    let _env = lock_env();
    let world = World::start(
        "answer",
        vec![ask_tool_call(), Script::Text("after-answer".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\n"),
        "notify-secret-three",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");
    wait_until("the card notice", || stub.seen().len() == 1);
    let card = stub.seen().remove(0);
    let decision_id = card.body["decision_id"]
        .as_str()
        .expect("a decision id")
        .to_string();

    // The same answer arrives at the terminal head, not in the chat.
    tui.answer_question(&decision_id, QuestionAnswer::choosing(1))
        .expect("answer from the TUI head");
    wait_until("the resolved notice", || stub.seen().len() == 2);
    let resolved = stub.seen().remove(1);
    assert_eq!(resolved.body["type"], "resolved", "{}", resolved.body);
    assert_eq!(resolved.body["label"], "alice", "{}", resolved.body);
    assert_eq!(
        resolved.body["session_id"],
        world.session.as_str(),
        "{}",
        resolved.body
    );
    assert_eq!(
        resolved.body["model_id"],
        current_model_id(&world).as_str(),
        "{}",
        resolved.body
    );
    assert_eq!(
        card.body["req_id"], card.body["decision_id"],
        "{}",
        card.body
    );
    assert_eq!(resolved.body["decision_id"], decision_id.as_str());
    assert_eq!(
        resolved.body["req_id"],
        decision_id.as_str(),
        "the pushed payload carries req_id so the dock can refetch: {}",
        resolved.body
    );
    assert_eq!(
        resolved.body["note"], "answered in a terminal head",
        "{}",
        resolved.body
    );
    // The two pushes are the contract the LibreChat staging mock replays.
    let v = volatile_titled(&world);
    assert_golden("notify-card.json", &pretty(&normalise(&card.raw, &v)));
    assert_golden(
        "notify-resolved.json",
        &pretty(&normalise(&resolved.raw, &v)),
    );
}

#[test]
fn a_notified_card_is_answered_by_the_cards_api_without_a_resolved_notice() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;

    let _env = lock_env();
    let world = World::start(
        "chatans",
        vec![ask_tool_call(), Script::Text("using-sqlite-marker".into())],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\n"),
        "notify-secret-five",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");
    wait_until("the card notice", || stub.seen().len() == 1);
    let noticed = stub.seen();
    let req_id = noticed[0].body["req_id"]
        .as_str()
        .expect("req_id in the push")
        .to_string();
    assert_eq!(
        noticed[0].body["decision_id"],
        req_id.as_str(),
        "{}",
        noticed[0].body
    );

    // The notification's message is in the chat; the card is answered through the card API,
    // under this same LibreChat account, so no resolved notice is posted back.
    let (status, answered) = answer_card(
        addr,
        &current_model_id(&world),
        &req_id,
        json!({"choice": 2}),
    );
    assert_eq!(status, 200, "{answered}");
    wait_until("the choice reached a second round", || {
        world.fake.requests().len() == 2
    });
    assert!(
        world.fake.requests()[1].contains("sqlite"),
        "{}",
        world.fake.requests()[1]
    );
    wait_until("the answered turn continued", || {
        assistant_said(&world, "using-sqlite-marker")
    });
    std::thread::sleep(Duration::from_millis(500));
    let after = stub.seen();
    assert_eq!(
        after.len(),
        1,
        "an answer from that LibreChat account sends no resolved notice: {after:?}"
    );
}

#[test]
fn the_last_librechat_account_gets_the_card_when_two_tokens_exist() {
    use letibot_sessionlog::client::HeadClient;
    use letibot_sessionlog::protocol::PromptDelivery;

    let _env = lock_env();
    let world = World::start(
        "label",
        vec![
            Script::Text("first-answer".into()),
            ask_tool_call(),
            Script::Text("after".into()),
        ],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\nphone {TOKEN_B}\n"),
        "notify-secret-four",
    );
    wait_until("the watch head attaches", || watch_attached(&world));

    // Alice's account drives one completion; the session now belongs to that label.
    let (status, said) = chat(addr, &model_id(&world), "hello");
    assert_eq!(status, 200, "{said}");

    let (mut tui, _hello, _reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-r652",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "start a question",
        Vec::new(),
        None,
        None,
        PromptDelivery::Queue,
    )
    .expect("prompt");
    wait_until("one notify POST", || stub.seen().len() == 1);
    std::thread::sleep(Duration::from_millis(400));
    let seen = stub.seen();
    assert_eq!(
        seen.len(),
        1,
        "only the account that drove the session: {seen:?}"
    );
    assert_eq!(seen[0].body["label"], "alice", "{}", seen[0].body);
}

// ---------------------------------------------------------------------------
// Device-code pairing
// ---------------------------------------------------------------------------

const OP_SECRET: &str = "operator-secret-not-a-real-one";

static PAIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A head-api on loopback over a real token file and an operator secret: no daemon, no session.
fn pairing_server(ttl: Option<Duration>) -> (SocketAddr, std::path::PathBuf, Serving) {
    let n = PAIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("head-api-pair-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tokens");
    std::fs::write(&path, format!("alice {TOKEN_A}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let tokens = head_api::read_tokens(&path).expect("one token");
    let mut server = head_api::Server::new(
        tokens,
        dir.join("sessions.db"),
        dir.join("run"),
        HOST.into(),
    )
    .with_token_file(&path)
    .with_operator_secret(OP_SECRET);
    if let Some(ttl) = ttl {
        server = server.with_pair_ttl(ttl);
    }
    let (addr, serving) = serve_until_dropped(server);
    (addr, path, serving)
}

fn json_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

fn pair_start(addr: SocketAddr, hint: Option<&str>) -> (u16, Value) {
    let body = match hint {
        Some(h) => json!({ "client": "librechat", "account_hint": h }).to_string(),
        None => json!({ "client": "librechat" }).to_string(),
    };
    let (status, said) = call(addr, "POST", "/v1/pair/start", None, Some(&body));
    (status, json_of(&said))
}

fn pair_poll(addr: SocketAddr, secret: &str) -> (u16, Value) {
    let body = json!({ "device_secret": secret }).to_string();
    let (status, said) = call(addr, "POST", "/v1/pair/poll", None, Some(&body));
    (status, json_of(&said))
}

fn operator(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> (u16, Value) {
    let (status, said) = call(addr, method, path, Some(OP_SECRET), body);
    (status, json_of(&said))
}

/// A LibreChat account starts a pairing, a person approves the code in a letibot head
/// (the operator routes), the poller gets its token exactly once, the token works without a
/// restart, and revoking its label stops it at once.
#[test]
fn pairing_links_a_librechat_account_and_the_token_works_once() {
    let (addr, path, _serving) = pairing_server(None);

    let (status, started) = pair_start(addr, Some("alex"));
    assert_eq!(status, 200, "{started}");
    let code = started["code"].as_str().expect("a code").to_string();
    let secret = started["device_secret"]
        .as_str()
        .expect("the device secret")
        .to_string();
    assert!(code.contains('-'), "{code}");
    assert_eq!(started["expires_in"], 300);
    assert_eq!(started["interval"], 2);

    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "pending");
    assert_eq!(polled["interval"], 2);

    // The operator routes refuse without the secret and with a token-file bearer.
    let (status, _) = call(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        None,
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 401, "an operator route answered without its secret");
    let (status, _) = call(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        Some(TOKEN_A),
        Some(&json!({ "code": code }).to_string()),
    );
    assert_eq!(status, 401, "a head-api token is not the operator secret");

    let (status, looked) = operator(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200, "{looked}");
    assert_eq!(looked["account_hint"], "alex");
    assert_eq!(looked["state"], "pending");
    assert!(looked["expires_in"].as_u64().unwrap_or(0) > 0);

    // Approve it: the token file gains one labelled line and the server needs no restart.
    let (status, approved) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200, "{approved}");
    assert_eq!(approved["label"], "librechat:alex");
    let created = approved["created"].as_str().expect("a date").to_string();
    assert_eq!(created.len(), 10, "{created}");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("librechat:alex "), "{text}");
    assert!(text.contains(&created), "{text}");

    // The poller gets the token once, and the token authenticates with no restart.
    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "approved");
    assert_eq!(polled["label"], "librechat:alex");
    let token = polled["token"].as_str().expect("the token").to_string();
    assert!(!token.is_empty());
    let (status, _) = call(addr, "GET", "/v1/models", Some(&token), None);
    assert_eq!(
        status, 200,
        "the approved token must work without a restart"
    );

    // Single-use: the second poll hears denied and never the token again.
    let (status, again) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["state"], "denied");
    assert!(again.get("token").is_none(), "{again}");

    // The listing names the linked label and its date.
    let (status, links) = operator(addr, "GET", "/v1/operator/links", None);
    assert_eq!(status, 200, "{links}");
    assert!(
        links["links"]
            .as_array()
            .expect("links")
            .iter()
            .any(|l| l["label"] == "librechat:alex" && l["created"] == created.as_str()),
        "{links}"
    );

    // Revoking the label takes the token out at once; the original token still works.
    let (status, revoked) = operator(
        addr,
        "POST",
        "/v1/operator/revoke",
        Some(&json!({"label": "librechat:alex"}).to_string()),
    );
    assert_eq!(status, 200, "{revoked}");
    assert_eq!(revoked["revoked"], 1);
    let (status, _) = call(addr, "GET", "/v1/models", Some(&token), None);
    assert_eq!(status, 401, "a revoked token must stop working at once");
    let (status, _) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "the other token is untouched");
}

/// A code that waits past its life answers expired to the poll and refuses approval.
#[test]
fn an_expired_code_never_approves() {
    let (addr, _, _serving) = pairing_server(Some(Duration::from_secs(1)));
    let (status, started) = pair_start(addr, Some("alex"));
    assert_eq!(status, 200, "{started}");
    let code = started["code"].as_str().unwrap().to_string();
    let secret = started["device_secret"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(1300));
    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "expired");
    let (status, refused) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 410, "{refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("expired"),
        "{refused}"
    );
}

/// A client cancel or an operator deny is heard by the next poll, and an approved code
/// cannot be approved again.
#[test]
fn cancel_deny_and_reuse_are_refused_by_name() {
    let (addr, _, _serving) = pairing_server(None);

    // Client cancel.
    let (_, started) = pair_start(addr, Some("alex"));
    let secret = started["device_secret"].as_str().unwrap().to_string();
    let (status, cancelled) = call(
        addr,
        "POST",
        "/v1/pair/cancel",
        None,
        Some(&json!({ "device_secret": secret }).to_string()),
    );
    assert_eq!(status, 200);
    assert_eq!(json_of(&cancelled)["state"], "denied");
    let (_, polled) = pair_poll(addr, &secret);
    assert_eq!(polled["state"], "denied");
    let code = started["code"].as_str().unwrap().to_string();
    let (status, refused) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 410, "{refused}");

    // Operator deny.
    let (_, started) = pair_start(addr, Some("sam"));
    let code = started["code"].as_str().unwrap().to_string();
    let secret = started["device_secret"].as_str().unwrap().to_string();
    let (status, denied) = operator(
        addr,
        "POST",
        "/v1/operator/pair/deny",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200, "{denied}");
    assert_eq!(denied["state"], "denied");
    let (_, polled) = pair_poll(addr, &secret);
    assert_eq!(polled["state"], "denied");

    // Approved once, never twice: a second approve before the poll is refused as already
    // approved, and after the one poll consumed the code as already used.
    let (_, started) = pair_start(addr, Some("lee"));
    let code = started["code"].as_str().unwrap().to_string();
    let secret = started["device_secret"].as_str().unwrap().to_string();
    let (status, _) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 200);
    let (status, again) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 409, "{again}");
    assert!(
        again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already approved"),
        "{again}"
    );
    let (status, polled) = pair_poll(addr, &secret);
    assert_eq!(status, 200, "{polled}");
    assert_eq!(polled["state"], "approved");
    let (status, again) = operator(
        addr,
        "POST",
        "/v1/operator/pair/approve",
        Some(&json!({"code": code}).to_string()),
    );
    assert_eq!(status, 410, "{again}");
    assert!(
        again["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already used"),
        "{again}"
    );
}

/// Unknown codes and secrets are 404, bad bodies 400, and starts are rate-limited.
#[test]
fn bad_pairing_requests_are_refused() {
    let (addr, _, _serving) = pairing_server(None);
    let (status, polled) = pair_poll(addr, "not-a-device-secret");
    assert_eq!(status, 404, "{polled}");
    let (status, _) = pair_poll(addr, "");
    assert_eq!(status, 400);
    let (status, looked) = operator(
        addr,
        "POST",
        "/v1/operator/pair/lookup",
        Some(&json!({"code": "ZZZ-ZZZ"}).to_string()),
    );
    assert_eq!(status, 404, "{looked}");

    let (status, bad) = pair_start(addr, None);
    assert_eq!(status, 200, "no hint is allowed: {bad}");
    let (status, refused) = call(
        addr,
        "POST",
        "/v1/pair/start",
        None,
        Some(&json!({ "client": "libre chat" }).to_string()),
    );
    assert_eq!(status, 400, "{refused}");

    // Six starts per address inside a minute, and the seventh is answered 429.
    let mut limited = 0u16;
    for _ in 0..7 {
        let (status, _) = pair_start(addr, Some("alex"));
        limited = status;
    }
    assert_eq!(limited, 429, "the start route is not rate-limited");
}

/// A turn that fails in the daemon reaches LibreChat as an OpenAI-style error rather than
/// as text or as a stream left open. The refusal the provider answered is a note the TUI files
/// beside the conversation, so the chat is told it first - and the stream it opened ends on the
/// error chunk that carries the failure's own words.
#[test]
fn a_failed_turn_reaches_librechat_as_an_openai_error() {
    let _env = lock_env();
    let world = World::start(
        "turnfailed",
        vec![Script::Fail {
            status: 400,
            body: r#"{"error":{"message":"the endpoint cannot answer this"}}"#.into(),
        }],
    );
    let addr = start_server(&world);
    expose(&world);
    let (status, body) = chat(addr, &model_id(&world), "say hello");
    assert_eq!(status, 200, "the note opened the stream: {body}");
    let note = fence_json(&streamed_content(&sse_chunks(&body)), "notice")
        .expect("the refusal note rides the stream");
    assert_eq!(note["code"], "provider_refusal_body", "{body}");
    assert_eq!(note["level"], "info", "{body}");
    let err = sse_chunks(&body)
        .into_iter()
        .find_map(|c| c["error"].as_object().cloned())
        .unwrap_or_else(|| panic!("a failed turn was not an error: {body}"));
    assert_eq!(err["type"], "server_error", "{body}");
    let msg = err["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("the endpoint cannot answer this"),
        "the failure's own words are the message: {body}"
    );
    assert!(
        body.find("provider_refusal_body").expect("the note")
            < body.find("turn_failed").expect("the error"),
        "the note came before the error it explains: {body}"
    );
}

/// A daemon whose model endpoint never answers ends the completion at the first-token
/// deadline with a `letibot-notice` in its text instead of holding the stream open for half an
/// hour - the chat draws what happened rather than saving an empty bubble.
#[test]
fn a_turn_with_no_first_token_ends_at_the_deadline_with_a_notice() {
    let _env = lock_env();
    let gate = Gate::new();
    // A warm-up turn first: the worker opens the session before it takes its first prompt, and a
    // short deadline started during that open would see a prompt still on the queue.
    let world = World::start(
        "nft",
        vec![Script::Text("warm-up".into()), Script::Silent(gate.clone())],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "warm up");
    assert_eq!(status, 200, "the warm-up turn did not answer: {body}");
    let short = start_server_patience(&world, Some(Duration::from_secs(2)));
    let started = std::time::Instant::now();
    let (status, body) = chat(short, &model, "say hello");
    let took = started.elapsed();
    assert_eq!(status, 200, "the deadline ends the completion: {body}");
    let content = streamed_content(&sse_chunks(&body));
    let notice = fence_json(&content, "notice").expect("a letibot-notice fence");
    assert_eq!(notice["code"], "completion_no_reply", "{content}");
    assert_eq!(notice["level"], "warn", "{content}");
    assert!(
        notice["text"]
            .as_str()
            .unwrap_or_default()
            .contains("the turn started"),
        "the turn started, so the notice says so: {content}"
    );
    assert!(
        took >= Duration::from_millis(1500),
        "returned before the deadline: {took:?}"
    );
    assert!(
        took < Duration::from_secs(10),
        "sat {took:?} past a short deadline"
    );
    gate.release();
}

/// A turn that outlives the completion's deadline ends on a `turn_continues` info notice
/// with `finish_reason: stop` - never a 502 a client retries - and names the follow route; a
/// follow-on then picks up the rest of the same running turn.
#[test]
fn a_turn_that_outlives_the_stream_ends_with_a_notice_and_a_follow_picks_it_up() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "tlong",
        vec![
            // A warm-up turn first: the worker opens the session before it takes its first prompt,
            // and a short deadline started during that open would see a prompt still on the queue.
            Script::Text("warm-up".into()),
            Script::HoldAfterFirst {
                first: "before-the-deadline".into(),
                rest: vec![
                    json!({"choices":[{"delta":{"content":"after-the-deadline"}}]}),
                    json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                ],
                gate: gate.clone(),
            },
        ],
    );
    expose(&world);
    let model = model_id(&world);
    let (status, body) = chat(start_server(&world), &model, "warm up");
    assert_eq!(status, 200, "the warm-up turn did not answer: {body}");
    let addr = start_server_turn(&world, Duration::from_secs(6));
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let started = std::time::Instant::now();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    // The first delta must land before the deadline: this is a turn that outlives its stream, not a
    // prompt that never started.
    let head = read_until(&mut stream, "before-the-deadline");
    assert!(
        head.contains("before-the-deadline"),
        "the first delta never arrived: {head}"
    );
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    let (_, rest) = read_all(stream);
    let body = format!(
        "{}{rest}",
        head.split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or_default()
    );
    let took = started.elapsed();
    assert_eq!(status, 200, "the deadline ends the completion: {body}");
    let chunks = sse_chunks(&body);
    let content = streamed_content(&chunks);
    assert!(
        content.starts_with("before-the-deadline"),
        "the stream keeps what the turn had said: {content}"
    );
    let notice = fence_json(&content, "notice").expect("a letibot-notice fence");
    assert_eq!(notice["code"], "turn_continues", "{content}");
    assert_eq!(notice["level"], "info", "{content}");
    assert_eq!(
        notice["text"], "the session is still working; the rest of this turn arrives in the chat",
        "{content}"
    );
    assert_eq!(notice["follow"]["method"], "POST", "{content}");
    assert_eq!(
        notice["follow"]["path"], "/v1/chat/completions",
        "{content}"
    );
    assert_eq!(notice["follow"]["body"]["stream"], true, "{content}");
    assert_eq!(
        notice["follow"]["body"]["letibot"]["follow"], true,
        "{content}"
    );
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{body}"
    );
    assert!(body.contains("data: [DONE]"), "{body}");
    assert!(
        took >= Duration::from_millis(1500),
        "returned before the deadline: {took:?}"
    );
    assert!(
        took < Duration::from_secs(10),
        "sat {took:?} past a short deadline"
    );
    assert_golden(
        "completion-turn-continues.sse",
        &normalise(&body, &volatile(&world)),
    );

    let hub = world.registry.get(&world.session).expect("the hub");
    wait_until("the timed-out head to detach", || hub.attached_heads() == 0);
    let follow = json!({
        "model": model,
        "stream": true,
        "letibot": {"follow": true},
    })
    .to_string();
    let follow = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&follow));
    wait_until("the follow completion to attach", || {
        hub.attached_heads() == 1
    });
    gate.release();
    let (status, body) = read_all(follow);
    assert_eq!(status, 200, "{body}");
    let chunks = sse_chunks(&body);
    assert_eq!(streamed_content(&chunks), "after-the-deadline", "{body}");
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{body}"
    );
    assert!(body.contains("data: [DONE]"), "{body}");
    assert_golden(
        "completion-follow-after-timeout.sse",
        &normalise(&body, &volatile(&world)),
    );
}

/// A question's `DecisionRequested` as a head sees it. `relayed` is what `queue_asks`
/// and `seat_asks` publish onto a session - another board's req_id and a `subagent` naming who
/// asks; otherwise it reads as this session's own (`q-<session>-…`, no `subagent`).
fn question_event(
    req_id: &str,
    session: &str,
    choices: &[&str],
    relayed: bool,
) -> letibot_sessionlog::event::SessionEvent {
    use letibot_sessionlog::event::{OnTimeout, SessionEvent, SubagentAsk};
    SessionEvent::DecisionRequested {
        req_id: req_id.into(),
        subagent: relayed.then(|| SubagentAsk {
            handle: "cc@artifacts".into(),
            task: "artifacts row".into(),
            root: session.into(),
            role: String::new(),
        }),
        kind: "question".into(),
        call_id: None,
        access: String::new(),
        summary: "which toolchain should the artifacts build use?".into(),
        target: String::new(),
        write_targets: Vec::new(),
        edits: Vec::new(),
        detail: if relayed {
            "its board row: artifacts"
        } else {
            "the migration targets one"
        }
        .into(),
        options: Vec::new(),
        options_note: String::new(),
        choices: choices.iter().map(|s| s.to_string()).collect(),
        because: if relayed {
            "the seat asks you on its board"
        } else {
            "the schema depends on it"
        }
        .into(),
        advice: None,
        shadow: None,
        deadline: None,
        on_timeout: OnTimeout::Ask,
    }
}

/// A board-wide operator question as `queue_asks`/`seat_asks` relay it onto a session.
fn board_question(
    req_id: &str,
    session: &str,
    choices: &[&str],
) -> letibot_sessionlog::event::SessionEvent {
    question_event(req_id, session, choices, true)
}

/// This session's own question, as the dock lists it.
fn own_question(
    req_id: &str,
    session: &str,
    choices: &[&str],
) -> letibot_sessionlog::event::SessionEvent {
    question_event(req_id, session, choices, false)
}

/// A board question relayed here is never answered by a chat message - "test", and
/// even a choice of it, are prompts - and is the dock's: listed with who asks, answered through the
/// card API, the same `Answer` frame a TUI head sends, which settles the asking seat's row.
#[test]
fn a_board_question_is_never_answered_by_a_chat_message() {
    let _env = lock_env();
    let world = World::start_with_seat_board(
        "boardq",
        vec![
            Script::Text("the-prompt-answered".into()),
            Script::Text("the-choice-is-a-prompt-too".into()),
        ],
        SEAT,
        vec![asking_row()],
    );
    expose(&world);
    let req_id = wait_for_seat_ask(&world);
    let (roster, _room, _asker) = asking_room(&world);
    let addr = start_server_with(&world, None, Some(roster));
    let model = model_id(&world);

    // The dock lists it as the board's, naming who asks - as the room does - and on which row.
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let list = listed["cards"].as_array().expect("cards");
    assert_eq!(list.len(), 1, "{listed}");
    assert_eq!(list[0]["req_id"], req_id.as_str(), "{listed}");
    assert_eq!(list[0]["owner"], "board", "{listed}");
    assert_eq!(list[0]["seat"], NAMED, "{listed}");
    assert_eq!(list[0]["seat_id"], SEAT, "{listed}");
    assert_eq!(list[0]["board_row"], ROW, "{listed}");
    assert_eq!(list[0]["choices"][1]["label"], OPTIONS[1], "{listed}");

    // "test", and even a choice of the board question, are prompts: the row still waits.
    let (status, body) = chat(addr, &model, "test");
    assert_eq!(status, 200, "the prompt did not run: {body}");
    assert!(
        streamed_content(&sse_chunks(&body)).contains("the-prompt-answered"),
        "the message was delivered as a prompt: {body}"
    );
    let (status, body) = chat(addr, &model, "1");
    assert_eq!(status, 200, "the prompt did not run: {body}");
    assert!(
        streamed_content(&sse_chunks(&body)).contains("the-choice-is-a-prompt-too"),
        "a choice of a board question is still the operator's prompt: {body}"
    );
    assert!(
        world.fake.requests()[0].contains("test") && world.fake.requests()[1].contains("1"),
        "the model read the operator's words: {:?}",
        world.fake.requests()
    );
    assert!(
        seat_row_answer(&world).is_none(),
        "a chat message answered the seat's question: {:?}",
        Store::open(&world.store_path)
            .unwrap()
            .seat_todos(SEAT)
            .unwrap()
    );

    // The card API answers it, and the answer lands on the asking seat's row.
    let (status, answered) = answer_card_raw(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 200, "{answered}");
    assert_golden(
        "cards-answer-board-200.json",
        &normalise(&reply(status, &answered), &volatile(&world)),
    );
    wait_until("the seat's row carries the answer", || {
        seat_row_answer(&world).is_some()
    });
    let want = format!("the operator chose \"{}\"", OPTIONS[0]);
    assert_eq!(
        seat_row_answer(&world).as_deref(),
        Some(want.as_str()),
        "the choice, by its words, is what the row keeps"
    );
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    assert!(
        listed["cards"].as_array().is_none_or(|c| c.is_empty()),
        "an answered board question is still listed: {listed}"
    );
    // The same card again is stale.
    let (status, stale) = answer_card(addr, &model, &req_id, json!({"choice": 2}));
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["error"], "stale", "{stale}");
    assert_eq!(stale["code"], "card_expired", "{stale}");
}

/// The session's own row in `GET /v1/sessions`, and its status.
fn the_session_row(addr: SocketAddr, session: &str) -> (Value, Value) {
    let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let row = v["sessions"]
        .as_array()
        .expect("sessions")
        .iter()
        .find(|r| r["id"] == session)
        .expect("the session's row")
        .clone();
    let model = row["model_id"].as_str().expect("the model id");
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/status"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    (row, serde_json::from_str(&body).unwrap())
}

/// A question relayed from a Claude Code seat's board is the dock's on this session, never the
/// session's own block: the row says `idle` with that card counted apart (`board_cards`), where
/// until 2026-12-26 every relayed card made the row `asking` and a chat showed the main session
/// waiting on another seat's answer. The session's own card is what makes it `asking`, and the
/// relayed one is still counted beside it.
#[test]
fn a_relayed_board_question_does_not_make_the_session_asking() {
    let _env = lock_env();
    let world = World::start_with_seat_board(
        "boardstate",
        vec![Script::Text("answered".into())],
        SEAT,
        vec![asking_row()],
    );
    expose(&world);
    let board = wait_for_seat_ask(&world);
    let addr = start_server(&world);

    let (row, chip) = the_session_row(addr, &world.session);
    assert_eq!(row["live"], true, "{row}");
    assert_eq!(row["state"], "idle", "the row: {row}");
    assert_eq!(row["open_cards"], 1, "the dock still lists it: {row}");
    assert_eq!(row["board_cards"], 1, "{row}");
    assert_eq!(chip["state"], "idle", "the chip: {chip}");
    assert_eq!(chip["board_cards"], 1, "{chip}");
    // And the dock does list it, as the board's.
    let model = model_id(&world);
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let cards = listed["cards"].as_array().expect("cards");
    assert_eq!(cards.len(), 1, "{listed}");
    assert_eq!(cards[0]["req_id"], board.as_str(), "{listed}");
    assert_eq!(cards[0]["owner"], "board", "{listed}");

    // The session's own question is its block: `asking`, both cards counted, the relayed one apart.
    let hub = world.registry.get(&world.session).expect("the hub");
    hub.publish(own_question(
        &format!("q-{}-0001", world.session),
        &world.session,
        &["postgres", "sqlite"],
    ));
    wait_until("the own card is the session's block", || {
        let (row, chip) = the_session_row(addr, &world.session);
        row["state"] == "asking" && chip["state"] == "asking"
    });
    let (row, chip) = the_session_row(addr, &world.session);
    assert_eq!(row["open_cards"], 2, "{row}");
    assert_eq!(row["board_cards"], 1, "{row}");
    assert_eq!(chip["board_cards"], 1, "{chip}");
}

/// Plain text is the operator's next prompt, never a silent free answer to the session's
/// own question card; a choice number answers it, and the queued prompt runs after.
#[test]
fn own_question_plain_text_is_the_next_prompt() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_ask_1".into(),
            name: "ask_user_question".into(),
            arguments: json!({
                "question": "which database should the migration target?",
                "options": ["postgres", "sqlite"],
            }),
        },
        Script::Text("first-answer".into()),
        Script::Text("hello-answer".into()),
    ];
    let world = World::start("ownq", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "start a question");
    assert_eq!(status, 200, "{first}");
    let open: Vec<String> = world
        .registry
        .get(&world.session)
        .expect("the hub")
        .snapshot()
        .open_decisions
        .iter()
        .map(|d| d.req_id.clone())
        .collect();
    let req_id = open
        .first()
        .cloned()
        .expect("the own question card is open");
    assert!(req_id.starts_with("q-"), "an own question's id: {req_id}");

    // Plain text is no answer: the card stays open, the text is queued as a prompt, and the
    // completion ends on its deadline with a notice naming what holds it.
    let short = start_server_patience(&world, Some(Duration::from_secs(2)));
    let (status, body) = chat(short, &model, "hello");
    assert_eq!(
        status, 200,
        "a prompt queued behind an open card ends with a notice at the first-token deadline: {body}"
    );
    let content = streamed_content(&sse_chunks(&body));
    let notice = fence_json(&content, "notice").expect("a letibot-notice fence");
    assert_eq!(notice["code"], "completion_no_reply", "{content}");
    let said = notice["text"].as_str().unwrap_or_default();
    assert!(said.contains("has not started a turn"), "{said}");
    assert!(said.contains("waiting on:"), "{said}");
    let hub = world.registry.get(&world.session).expect("the hub");
    assert!(
        hub.snapshot()
            .open_decisions
            .iter()
            .any(|d| d.req_id == req_id),
        "the question was answered by plain text: {:?}",
        hub.snapshot().open_decisions
    );

    // The card API answers it; the queued prompt then runs as a turn of its own.
    let (status, answered) = answer_card(addr, &model, &req_id, json!({"choice": 2}));
    assert_eq!(status, 200, "{answered}");
    wait_until("the answered turn continued", || {
        assistant_said(&world, "first-answer")
    });
    wait_until("the queued prompt runs", || {
        world.fake.requests().iter().any(|r| r.contains("hello"))
    });
}

/// Text that names no option of a permission card is the operator's next prompt, not a
/// chat reply about the card that is dropped on the floor.
#[test]
fn own_permission_plain_text_is_the_next_prompt() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_write_1".into(),
            name: "write".into(),
            arguments: json!({"path": "out.txt", "content": "hello\n"}),
        },
        Script::Text("after-permission".into()),
        Script::Text("hello-answer".into()),
    ];
    let world = World::start("ownp", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "write the file");
    assert_eq!(status, 200, "{first}");
    let card = streamed_content(&sse_chunks(&first));
    assert!(card.contains("The session needs permission"), "{card}");
    let req_id = world
        .registry
        .get(&world.session)
        .expect("the hub")
        .snapshot()
        .open_decisions
        .first()
        .map(|d| d.req_id.clone())
        .expect("the permission card is open");

    // Not an option: delivered as a prompt (queued behind the card), never a chat reply; the
    // completion ends on its deadline with a notice saying the prompt has not started a turn.
    let short = start_server_patience(&world, Some(Duration::from_secs(2)));
    let (status, body) = chat(short, &model, "hello");
    assert_eq!(
        status, 200,
        "a prompt queued behind an open card ends with a notice at the first-token deadline: {body}"
    );
    let content = streamed_content(&sse_chunks(&body));
    let notice = fence_json(&content, "notice").expect("a letibot-notice fence");
    assert_eq!(notice["code"], "completion_no_reply", "{content}");
    assert!(
        notice["text"]
            .as_str()
            .unwrap_or_default()
            .contains("has not started a turn"),
        "{content}"
    );
    assert!(
        !body.contains("waiting on a permission card"),
        "the message was dropped as a chat reply about the card: {body}"
    );
    let hub = world.registry.get(&world.session).expect("the hub");
    assert!(
        hub.snapshot()
            .open_decisions
            .iter()
            .any(|d| d.req_id == req_id),
        "the card was answered by text that named no option"
    );

    // Grant the card through the card API; the queued prompt runs after the turn it waited on.
    let (status, answered) = answer_card(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 200, "{answered}");
    wait_until("the granted turn continued", || {
        assistant_said(&world, "after-permission")
    });
    wait_until("the queued prompt runs", || {
        world.fake.requests().iter().any(|r| r.contains("hello"))
    });
}

// ---------------------------------------------------------------------------
// Only an own card is written into a completion; the dock and the push carry more
// ---------------------------------------------------------------------------

/// A seat whose board asks the operator, as the bridge's `todo_write` leaves it in the store: the
/// daemon's first idle pass relays the question onto its main session (`seat_asks`). The id is raw,
/// which is what a board is keyed by; a chat must never be shown it.
const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
/// What the room calls that seat, and what a card must say without the room's answer.
const NAMED: &str = "letibot@lab2x1";
const DRAWN: &str = "…456789ab@lab2x1";
const ROW: &str = "Ship the card dock";
const QUESTION: &str = "Ship the card dock: pin board questions too?";
const OPTIONS: [&str; 2] = ["pin them", "stream them"];

/// A room coordinator that knows `SEAT` by its nick `letibot`, as a live Claude Code bridge's
/// seat is known: the roster head-api is given, so a card names the seat as `room_who` would.
/// The coordinator and the asking seat's connection stay alive as long as the test holds them.
fn asking_room(
    world: &World,
) -> (
    Arc<dyn head_api::SeatRoster>,
    letibot_room::server::Server,
    letibot_room::client::Client,
) {
    use letibot_room::{Event, Room, Seat, Speaker, room_name};
    let coordinator =
        letibot_room::server::Server::serve(&world.dir.path().join("room.sock"), Room::new())
            .expect("a coordinator");
    let _ = coordinator.with_seat_host("lab2x1");
    let asker = letibot_room::client::Client::connect_seated(
        coordinator.path(),
        Speaker::top_level("cc@boardq"),
        room_name(&coordinator.name(), ""),
        Seat::External,
        SEAT,
        "letibot",
        Arc::new(|_: &Event| {}),
    )
    .expect("the asking seat");
    (
        Arc::new(head_api::RoomRoster::at(coordinator.path())),
        coordinator,
        asker,
    )
}

fn asking_row() -> TodoItem {
    TodoItem {
        content: ROW.into(),
        status: TodoStatus::InProgress,
        by: TodoBy::Model,
        when: None,
        needs: vec![TodoNeed::Operator {
            question: QUESTION.into(),
            options: OPTIONS.iter().map(|s| s.to_string()).collect(),
        }],
        priority: None,
        raised_by: None,
    }
}

/// The relayed card's id, once the daemon's first idle pass has posted it.
fn wait_for_seat_ask(world: &World) -> String {
    let hub = world.registry.get(&world.session).expect("the hub");
    wait_until("the daemon relays the seat's question", || {
        hub.snapshot()
            .open_decisions
            .iter()
            .any(|d| d.req_id.starts_with("seat-ask:"))
    });
    hub.snapshot()
        .open_decisions
        .into_iter()
        .find(|d| d.req_id.starts_with("seat-ask:"))
        .expect("the relayed card")
        .req_id
}

/// What the seat's row keeps of the operator's answer, `None` while it still waits.
fn seat_row_answer(world: &World) -> Option<String> {
    Store::open(&world.store_path)
        .expect("the store")
        .seat_todos(SEAT)
        .expect("the seat's board")
        .into_iter()
        .filter(|row| row.content == ROW)
        .flat_map(|row| row.needs)
        .find_map(|need| match need {
            TodoNeed::Answered {
                question, reply, ..
            } if question == QUESTION => Some(reply),
            _ => None,
        })
}

/// A board question relayed onto the session mid-turn never enters the completion's text -
/// it is the dock's - and the stream carries on to the turn's reply.
#[test]
fn a_board_question_raised_mid_turn_never_enters_the_completion() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "before-the-relay".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"after-the-relay"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("bmid", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "before-the-relay");
    assert!(head.contains("before-the-relay"), "{head}");
    let hub = world.registry.get(&world.session).expect("the hub");
    let board = "seat-ask:cc@artifacts:0123456789abcdef";
    hub.publish(board_question(board, &world.session, &["cargo", "go"]));
    gate.release();
    let mut rest = Vec::new();
    stream
        .read_to_end(&mut rest)
        .expect("the rest of the stream");
    let all = format!("{head}{}", String::from_utf8_lossy(&rest));
    // The stream's body, as `read_all` would hand it back: the golden is the body, no headers.
    let (_, body) = all
        .split_once("\r\n\r\n")
        .expect("the headers, then the stream");
    let body = body.to_string();

    assert!(
        !body.contains("letibot-card"),
        "a board question entered the completion: {body}"
    );
    let chunks = sse_chunks(&body);
    assert_eq!(
        streamed_content(&chunks),
        "before-the-relayafter-the-relay",
        "the turn's reply never reached the chat: {body}"
    );
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{body}"
    );
    assert!(body.contains("data: [DONE]"), "{body}");
    assert!(
        hub.snapshot()
            .open_decisions
            .iter()
            .any(|d| d.req_id == board),
        "the board question was answered from the chat: {:?}",
        hub.snapshot().open_decisions
    );
    assert_golden(
        "completion-board-seat-ask.sse",
        &normalise(&body, &volatile(&world)),
    );
}

/// A board question is pushed to LibreChat as a board card - the same payload as an own
/// card plus `owner`, `seat` and `board_row` - so the dock and its notifications see it; the card
/// was open when the watch attached, which is the snapshot's half of the push.
#[test]
fn a_board_question_is_pushed_as_a_board_card() {
    let _env = lock_env();
    let world = World::start_with_seat_board(
        "bpush",
        vec![Script::Text("unused".into())],
        SEAT,
        vec![asking_row()],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let (roster, _room, _asker) = asking_room(&world);
    start_server_notifying_with(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\n"),
        "notify-secret-six",
        Some(roster),
    );
    wait_until("one notify POST", || stub.seen().len() == 1);
    let got = stub.seen().remove(0);
    assert_eq!(got.body["type"], "card", "{}", got.body);
    assert_eq!(got.body["owner"], "board", "{}", got.body);
    assert_eq!(got.body["seat"], NAMED, "{}", got.body);
    assert_eq!(got.body["seat_id"], SEAT, "{}", got.body);
    assert_eq!(got.body["board_row"], ROW, "{}", got.body);
    let markdown = got.body["markdown"].as_str().expect("card markdown");
    assert!(
        markdown.contains(&format!("**Board question from `{NAMED}`**"))
            && markdown.contains("1. pin them"),
        "the pushed card is headed by whose it is: {markdown}"
    );
    let card = fence_json(markdown, "card").expect("a letibot-card fence in the notice");
    assert_eq!(card["owner"], "board", "{card}");
    assert_eq!(card["seat"], NAMED, "{card}");
    assert_eq!(
        card["title"],
        format!("Board question from {NAMED}"),
        "{card}"
    );
    assert_golden(
        "notify-board-card.json",
        &pretty(&normalise(&got.raw, &volatile_titled(&world))),
    );
}

/// `GET /v1/cards` with one board question, one own permission and one own question open:
/// all three, oldest first, each saying whose it is - the list the dock's mock replays.
#[test]
fn the_cards_list_shows_the_own_cards_and_the_board_question_with_its_seat() {
    let _env = lock_env();
    let script = vec![
        Script::ToolCall {
            id: "call_write_1".into(),
            name: "write".into(),
            arguments: json!({"path": "out.txt", "content": "hello\n"}),
        },
        Script::Text("after-grant".into()),
    ];
    let world = World::start_with_seat_board("list", script, SEAT, vec![asking_row()]);
    expose(&world);
    let board = wait_for_seat_ask(&world);
    let (roster, _room, _asker) = asking_room(&world);
    let addr = start_server_with(&world, None, Some(roster));
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "write the file");
    assert_eq!(status, 200, "{first}");
    let content = streamed_content(&sse_chunks(&first));
    assert!(content.contains("The session needs permission"), "{first}");
    // The board card was open when the stream attached, and is still not the text's.
    assert!(
        !content.contains(QUESTION),
        "a board question entered the completion: {content}"
    );

    // The blocked turn cannot raise a second card: the own question is published onto the hub
    // as this session's (`q-<session>-…`, no `subagent`), so the dock has all three to list.
    let hub = world.registry.get(&world.session).expect("the hub");
    hub.publish(own_question(
        &format!("q-{}-0007", world.session),
        &world.session,
        &["postgres", "sqlite"],
    ));

    let (status, body) = call(
        addr,
        "GET",
        &format!("{PATH_CARDS}?model={model}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let listed: Value = serde_json::from_str(&body).unwrap();
    let cards = listed["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 3, "{body}");
    assert_eq!(cards[0]["req_id"], board.as_str(), "{body}");
    assert_eq!(cards[0]["owner"], "board", "{body}");
    assert_eq!(cards[0]["seat"], NAMED, "{body}");
    assert_eq!(cards[0]["seat_id"], SEAT, "{body}");
    assert_eq!(cards[0]["board_row"], ROW, "{body}");
    assert_eq!(cards[1]["kind"], "permission", "{body}");
    assert_eq!(cards[1]["owner"], "session", "{body}");
    assert_eq!(cards[2]["kind"], "question", "{body}");
    assert_eq!(cards[2]["owner"], "session", "{body}");
    assert_golden(
        "cards-list.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
}

/// Without a room's answer a board question names its seat by the printed handle `name@box`
/// the id alone draws - the short id at its box; the raw seat id stays in `seat_id` (and in the
/// daemon's own `because` sentence), and the title and the fence agree on the handle.
#[test]
fn a_board_question_names_its_seat_by_its_printed_handle() {
    let _env = lock_env();
    let world = World::start_with_seat_board(
        "ccseat",
        vec![Script::Text("unused".into())],
        SEAT,
        vec![asking_row()],
    );
    expose(&world);
    let req_id = wait_for_seat_ask(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} 2026-12-21 owner\n"),
        "notify-secret-six",
    );
    let model = model_id(&world);
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let card = &listed["cards"][0];
    assert_eq!(card["req_id"], req_id.as_str(), "{listed}");
    assert_eq!(card["seat"], DRAWN, "{listed}");
    assert_eq!(card["seat_id"], SEAT, "{listed}");
    let title = card["title"].as_str().expect("a title");
    assert_eq!(title, format!("Board question from {DRAWN}"), "{listed}");
    assert!(
        !title.contains("cc-2e4a9c1b"),
        "the raw seat id reached the title: {title}"
    );
    // The push and its fence carry the same handle, and the raw id only in `seat_id`.
    wait_until("one notify POST", || stub.seen().len() == 1);
    let got = stub.seen().remove(0);
    assert_eq!(got.body["seat"], DRAWN, "{}", got.body);
    assert_eq!(got.body["seat_id"], SEAT, "{}", got.body);
    let markdown = got.body["markdown"].as_str().expect("card markdown");
    assert!(
        markdown.contains(&format!("Board question from `{DRAWN}`"))
            && markdown.contains(&format!("\"seat\":\"{DRAWN}\"")),
        "{markdown}"
    );
}

/// `POST /v1/cards/answer` as the mock replays it: a choice out of range is 400 and the card
/// stays open, the right choice is 200 and the turn carries on, and the same card again is 409.
#[test]
fn the_cards_api_answers_out_of_range_right_then_stale() {
    let _env = lock_env();
    let world = World::start(
        "answ",
        vec![ask_tool_call(), Script::Text("after-answer".into())],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "start a question");
    assert_eq!(status, 200, "{first}");
    let (status, listed) = cards_of(addr, &model);
    assert_eq!(status, 200, "{listed}");
    let req_id = listed["cards"][0]["req_id"]
        .as_str()
        .expect("the open question")
        .to_string();
    let v = volatile(&world);

    let (status, body) = answer_card_raw(addr, &model, &req_id, json!({"choice": 9}));
    assert_eq!(status, 400, "{body}");
    assert_golden(
        "cards-answer-400-out-of-range.json",
        &normalise(&reply(status, &body), &v),
    );

    let (status, body) = answer_card_raw(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 200, "{body}");
    assert_golden(
        "cards-answer-200.json",
        &normalise(&reply(status, &body), &v),
    );
    wait_until("the answered turn continued", || {
        assistant_said(&world, "after-answer")
    });

    let (status, body) = answer_card_raw(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 409, "{body}");
    assert_golden(
        "cards-answer-409-stale.json",
        &normalise(&reply(status, &body), &v),
    );
    // A session no longer exposed holds no open card either: the same 409.
    let (status, gone) = answer_card(addr, "nobody@nowhere", &req_id, json!({"choice": 1}));
    assert_eq!(status, 409, "{gone}");
    assert_eq!(gone["code"], "card_expired", "{gone}");
}

/// Answering an own card mid-turn leaves the rest of the turn to a follow-on completion:
/// no prompt, the turn from now on, `stop` and `[DONE]` at its end.
#[test]
fn a_follow_completion_streams_the_rest_of_an_answered_turn() {
    let _env = lock_env();
    let gate = Gate::new();
    let script = vec![Script::HoldAfterFirst {
        first: "before-the-card".into(),
        rest: vec![
            json!({"choices":[{"delta":{"content":"after-the-card"}}]}),
            json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
        ],
        gate: gate.clone(),
    }];
    let world = World::start("follow", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "before-the-card");
    assert!(head.contains("before-the-card"), "{head}");
    let hub = world.registry.get(&world.session).expect("the hub");
    let req_id = format!("q-{}-0001", world.session);
    hub.publish(own_question(
        &req_id,
        &world.session,
        &["postgres", "sqlite"],
    ));
    let mut card = Vec::new();
    stream
        .read_to_end(&mut card)
        .expect("the card ends the completion");
    let card = String::from_utf8_lossy(&card);
    assert!(
        card.contains("letibot-card"),
        "the own card was not streamed: {card}"
    );
    wait_until("the first completion to detach", || {
        hub.attached_heads() == 0
    });

    let (status, answered) = answer_card(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["answered"], true, "{answered}");
    assert_eq!(
        answered["follow"], true,
        "an own card mid-turn opens a follow-on: {answered}"
    );

    let follow = json!({
        "model": model,
        "stream": true,
        "letibot": {"follow": true},
    })
    .to_string();
    // The answer route's own head is still counted until its Detach frame lands, so a count of
    // one is not yet the follow stream. What the test does next must not be published past a head
    // that is not attached: an attach starts at the tip and no event is replayed to it.
    wait_until("the answer head to detach", || hub.attached_heads() == 0);
    let follow = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&follow));
    wait_until("the follow completion to attach", || {
        hub.attached_heads() == 1
    });
    gate.release();
    let (status, body) = read_all(follow);
    assert_eq!(status, 200, "{body}");
    let chunks = sse_chunks(&body);
    assert_eq!(streamed_content(&chunks), "after-the-card", "{body}");
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{body}"
    );
    assert!(body.contains("data: [DONE]"), "{body}");
    assert_golden(
        "completion-follow-after-answer.sse",
        &normalise(&body, &volatile(&world)),
    );
}

/// A follow-on completion on an idle session answers at once with one empty content delta
/// and `stop`; `messages` is ignored and no prompt reaches the model.
#[test]
fn a_follow_completion_on_an_idle_session_answers_at_once() {
    let _env = lock_env();
    let world = World::start("fidle", vec![Script::Text("never-sent".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "ignored-in-follow"}],
        "letibot": {"follow": true},
    })
    .to_string();
    let started = std::time::Instant::now();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{body}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "follow waited on an idle session: {:?}",
        started.elapsed()
    );
    let chunks = sse_chunks(&body);
    assert_eq!(chunks.len(), 2, "one empty content delta then stop: {body}");
    assert_eq!(
        delta_field(&chunks[0], "content").as_deref(),
        Some(""),
        "{body}"
    );
    assert_eq!(chunks[1]["choices"][0]["finish_reason"], "stop", "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
    assert!(
        world.fake.requests().is_empty(),
        "a follow sent a prompt: {:?}",
        world.fake.requests()
    );
    assert_golden(
        "completion-follow-idle.sse",
        &normalise(&body, &volatile(&world)),
    );
}

/// A follow-on completion that meets another own card ends at it with the card fence, as
/// any completion does, and never streams past it.
#[test]
fn a_follow_completion_ends_at_the_next_own_card() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "fcard",
        vec![
            ask_tool_call(),
            Script::HoldAfterFirst {
                first: "after-the-first-answer".into(),
                rest: vec![
                    json!({"choices":[{"delta":{"content":"after-the-second-card"}}]}),
                    json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                ],
                gate: gate.clone(),
            },
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "start a question");
    assert_eq!(status, 200, "{first}");
    let hub = world.registry.get(&world.session).expect("the hub");
    let req_id = hub
        .snapshot()
        .open_decisions
        .first()
        .map(|d| d.req_id.clone())
        .expect("the first own card");
    let (status, answered) = answer_card(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["follow"], true, "{answered}");

    let follow = json!({
        "model": model,
        "stream": true,
        "letibot": {"follow": true},
    })
    .to_string();
    // The answer route's own head is still counted until its Detach frame lands, so a count of
    // one is not yet the follow stream. What the test does next must not be published past a head
    // that is not attached: an attach starts at the tip and no event is replayed to it.
    wait_until("the answer head to detach", || hub.attached_heads() == 0);
    let follow = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&follow));
    wait_until("the follow completion to attach", || {
        hub.attached_heads() == 1
    });
    // Same id space as the daemon's question counter: keep the hand-raised card out of it (R745).
    let second = format!("q-{}-hand-0002", world.session);
    hub.publish(own_question(&second, &world.session, &["alpha", "beta"]));
    let (status, body) = read_all(follow);
    assert_eq!(status, 200, "{body}");
    let chunks = sse_chunks(&body);
    let content = streamed_content(&chunks);
    let card = fence_json(&content, "card")
        .unwrap_or_else(|| panic!("the second own card's fence: {body}"));
    assert_eq!(card["kind"], "question", "{card}");
    assert_eq!(
        card["body"], "which toolchain should the artifacts build use?",
        "{card}"
    );
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{body}"
    );
    assert!(body.contains("data: [DONE]"), "{body}");
    assert!(
        !content.contains("after-the-second-card"),
        "the follow stream carried on past the card: {body}"
    );

    let (status, _) = answer_card(addr, &model, &second, json!({"choice": 1}));
    assert_eq!(status, 200);
    gate.release();
    wait_until("the turn to end", || !hub.turn_in_flight());
}

/// An own card raised before the follow completion attached is in its snapshot only, and the
/// turn waits on it: the follow ends at that card rather than waiting for an event already gone.
#[test]
fn a_follow_completion_ends_at_an_own_card_raised_before_it_attached() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "fcardpre",
        vec![
            ask_tool_call(),
            Script::HoldAfterFirst {
                first: "after-the-first-answer".into(),
                rest: vec![json!({"choices":[{"delta":{},"finish_reason":"stop"}]})],
                gate: gate.clone(),
            },
        ],
    );
    // A failed assertion must not leave the turn held: the world's drop waits for it.
    let held = gate.clone();
    world.on_drop(move || held.release());
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "start a question");
    assert_eq!(status, 200, "{first}");
    let hub = world.registry.get(&world.session).expect("the hub");
    let req_id = hub
        .snapshot()
        .open_decisions
        .first()
        .map(|d| d.req_id.clone())
        .expect("the first own card");
    let (status, answered) = answer_card(addr, &model, &req_id, json!({"choice": 1}));
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["follow"], true, "{answered}");

    // The follow reads the open set at attach: the first card must be folded away before the
    // second is raised, or the stream ends at the first card's fence.
    wait_until("the first card to settle", || {
        hub.snapshot()
            .open_decisions
            .iter()
            .all(|d| d.req_id != req_id)
    });
    // The daemon numbers asks `q-<session>-<n:04>` from one process-wide counter: a hand-raised
    // card wearing such a number reads as answered by card one, and the follow waits its full
    // 120 s for an event already gone (R745). Stay out of that id space.
    let second = format!("q-{}-hand-0002", world.session);
    hub.publish(own_question(&second, &world.session, &["alpha", "beta"]));
    let follow = json!({
        "model": model,
        "stream": true,
        "letibot": {"follow": true},
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&follow));
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    let card = fence_json(&content, "card")
        .unwrap_or_else(|| panic!("the second own card's fence: {body}"));
    assert_eq!(card["kind"], "question", "{card}");

    let (status, _) = answer_card(addr, &model, &second, json!({"choice": 1}));
    assert_eq!(status, 200);
    gate.release();
    wait_until("the turn to end", || !hub.turn_in_flight());
}

/// A follow-on completion without `stream: true` is refused with `follow_needs_stream`.
#[test]
fn a_follow_completion_needs_a_stream() {
    let _env = lock_env();
    let world = World::start("fns", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    for stream in [Some(false), None] {
        let mut body = json!({ "model": model, "letibot": {"follow": true} });
        if let Some(s) = stream {
            body["stream"] = json!(s);
        }
        let (status, said) = call(
            addr,
            "POST",
            PATH_CHAT,
            Some(TOKEN_A),
            Some(&body.to_string()),
        );
        assert_eq!(status, 400, "{said}");
        let v: Value = serde_json::from_str(&said).expect("an OpenAI error body");
        assert_eq!(v["error"]["code"], "follow_needs_stream", "{said}");
    }
    assert!(
        world.fake.requests().is_empty(),
        "a refused follow sent a prompt: {:?}",
        world.fake.requests()
    );
}

// ---------------------------------------------------------------------------
// Value cards. A program inside the session wants a value - `sudo`'s password, an `ssh`
// passphrase, a key `letibot-secret` was asked for by name. The dock shows the ASK as a card and
// answers it at its own door; the value goes to the program on one frame, and is written down in
// nothing anyone can later read back.
// ---------------------------------------------------------------------------

const PATH_CARDS_SECRET: &str = "/v1/cards/secret";

/// The one value these tests post. It must appear in none of the places a person can read back.
const SENTINEL: &str = "SENTINEL-hunter2-do-not-write-this-down-4f3c";

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_millis() as u64
}

/// One ask as `sudo`'s helper raises it: no key, so nothing may be kept and no second ask joins it.
fn sudo_want() -> letibot_sessionlog::vault::SecretWant {
    letibot_sessionlog::vault::SecretWant {
        prompt: "[sudo] password for dead: ".into(),
        command: "sudo apt-get install -y mc".into(),
        ..Default::default()
    }
}

/// One ask as `ssh`'s: a named key, a machine, and a command that is not sudo's own.
fn ssh_want() -> letibot_sessionlog::vault::SecretWant {
    letibot_sessionlog::vault::SecretWant {
        prompt: "Enter passphrase for key '~/.ssh/id_ed25519': ".into(),
        command: "git push origin main".into(),
        for_what: "push the release tag".into(),
        key: Some("ssh-id_ed25519".into()),
        keep: Some(Duration::from_secs(60)),
        host: "github.com".into(),
    }
}

/// Raise a secret ask on the session, as a helper's connection would. The receiver is the only
/// place the value can arrive, so a test that keeps it can say exactly what the program got.
#[allow(clippy::type_complexity)]
fn ask_secret(
    world: &World,
    want: &letibot_sessionlog::vault::SecretWant,
) -> (
    String,
    std::sync::mpsc::Receiver<Option<(String, Option<Duration>)>>,
) {
    world
        .registry
        .get(&world.session)
        .expect("the hub")
        .request_secret(want, now_ms() + 60_000)
}

fn post_secret_raw(addr: SocketAddr, body: Value) -> (u16, String) {
    call(
        addr,
        "POST",
        PATH_CARDS_SECRET,
        Some(TOKEN_A),
        Some(&body.to_string()),
    )
}

fn post_secret(addr: SocketAddr, model: &str, req_id: &str, extra: Value) -> (u16, Value) {
    let mut body = json!({ "model": model, "req_id": req_id });
    if let Some(obj) = extra.as_object() {
        for (k, v) in obj {
            body[k] = v.clone();
        }
    }
    let (status, said) = post_secret_raw(addr, body);
    (
        status,
        serde_json::from_str(&said).unwrap_or_else(|e| panic!("{e}: {said}")),
    )
}

/// One row of the dock's list, by its id.
fn listed_card(addr: SocketAddr, model: &str, req_id: &str) -> Option<Value> {
    cards_of(addr, model).1["cards"]
        .as_array()
        .and_then(|cards| cards.iter().find(|c| c["req_id"] == req_id).cloned())
}

/// The error word one reply carries.
fn error_word(said: &str) -> String {
    serde_json::from_str::<Value>(said)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_default()
}

/// head-api's own stderr for the length of a test: fd 2 into a file, so the same search that reads
/// the store reads the log too. Restored when the guard drops, panic or not.
struct StderrCapture {
    path: std::path::PathBuf,
    saved: i32,
}

impl StderrCapture {
    fn start(dir: &std::path::Path) -> StderrCapture {
        use std::os::unix::ffi::OsStrExt;
        let path = dir.join("head-api.stderr");
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("a path with no NUL");
        let fd = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
                0o600,
            )
        };
        assert!(fd >= 0, "could not open {}", path.display());
        let saved = unsafe { libc::dup(2) };
        assert!(saved >= 0, "could not save fd 2");
        assert!(
            unsafe { libc::dup2(fd, 2) } == 2,
            "could not point fd 2 at the file"
        );
        unsafe { libc::close(fd) };
        StderrCapture { path, saved }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.path).unwrap_or_default()
    }
}

impl Drop for StderrCapture {
    fn drop(&mut self) {
        unsafe {
            libc::dup2(self.saved, 2);
            libc::close(self.saved);
        }
    }
}

/// Every regular file under `dir`: the store, the session log, the run files - all of what a run
/// leaves on disk, which is what a leak would be left IN.
fn files_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

fn clip(text: &str) -> String {
    if text.len() <= 800 {
        return text.to_string();
    }
    let mut cut = 800;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &text[..cut])
}

/// An open secret ask is a value card - masked, no choices, no value - on the dock and in
/// the push that says it opened.
#[test]
fn a_secret_ask_is_a_value_card_in_the_dock_and_in_the_push() {
    let _env = lock_env();
    let world = World::start("sec1", vec![Script::Text("unused".into())]);
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\n"),
        "notify-secret-sudo",
    );
    wait_until("the watch head attaches", || watch_attached(&world));
    let model = model_id(&world);
    let (req_id, _rx) = ask_secret(&world, &sudo_want());

    wait_until("the value card is listed", || {
        listed_card(addr, &model, &req_id).is_some()
    });
    let (status, list) = cards_of(addr, &model);
    assert_eq!(status, 200, "{list}");
    let card = listed_card(addr, &model, &req_id).expect("the ask is on the dock");
    assert_eq!(card["kind"], "sudo", "{card}");
    assert_eq!(card["masked"], true, "a value card is masked: {card}");
    assert_eq!(card["title"], "sudo wants a password", "{card}");
    assert_eq!(card["owner"], "session", "{card}");
    assert_eq!(card["free_reply"], false, "{card}");
    assert_eq!(
        card["choices"],
        json!([]),
        "a value card has no ladder: {card}"
    );
    assert_eq!(card["waiting"], 1, "{card}");
    assert!(
        card["deadline_ms"].as_u64().is_some_and(|d| d > now_ms()),
        "the card says when the helper gives up: {card}"
    );
    let body = card["body"].as_str().expect("a body");
    assert!(body.contains("[sudo] password for dead:"), "{body}");
    assert!(body.contains("sudo apt-get install -y mc"), "{body}");
    for row in list["cards"].as_array().expect("a list") {
        assert!(
            row.get("value").is_none(),
            "a card row carries a value: {row}"
        );
    }

    let raw = call(
        addr,
        "GET",
        &format!("{PATH_CARDS}?model={model}"),
        Some(TOKEN_A),
        None,
    )
    .1;
    assert!(
        !raw.contains(SENTINEL),
        "the dock's list carries the value: {raw}"
    );
    // The list a dock reads for one open value card, pinned as the mock must replay it.
    assert_golden(
        "cards-list-secret.json",
        &normalise(&reply(200, &raw), &volatile(&world)),
    );

    wait_until("the card notice", || stub.seen().len() == 1);
    let got = &stub.seen()[0];
    assert_eq!(got.body["type"], "card", "{}", got.body);
    assert_eq!(got.body["req_id"], req_id.as_str(), "{}", got.body);
    let markdown = got.body["markdown"].as_str().expect("markdown");
    assert!(markdown.contains("**sudo wants a password**"), "{markdown}");
    assert!(markdown.contains("nowhere else"), "{markdown}");
    let fence = fence_json(markdown, "card").expect("a letibot-card fence in the notice");
    assert_eq!(fence["kind"], "sudo", "{fence}");
    assert_eq!(fence["masked"], true, "{fence}");
    assert_eq!(fence["options"], json!([]), "{fence}");
    assert!(
        fence.get("value").is_none(),
        "the fence carries a value: {fence}"
    );
    assert!(
        got.body.get("value").is_none(),
        "the push carries a value: {}",
        got.body
    );
    assert!(!got.raw.contains(SENTINEL), "the push carries the value");
    assert_golden(
        "notify-secret-card.json",
        &pretty(&normalise(&got.raw, &volatile_titled(&world))),
    );
}

/// The value arrives at the helper exactly as posted, once; the card goes off the dock and a
/// second post to it is a stale card.
#[test]
fn the_secret_route_gives_the_value_once_and_a_second_post_is_stale() {
    let _env = lock_env();
    let world = World::start("sec2", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (req_id, rx) = ask_secret(&world, &sudo_want());
    wait_until("the value card is listed", || {
        listed_card(addr, &model, &req_id).is_some()
    });

    let (status, said) = post_secret_raw(
        addr,
        json!({ "model": model, "req_id": req_id, "value": SENTINEL }),
    );
    assert_eq!(status, 200, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&said).expect("json")["accepted"],
        true,
        "{said}"
    );
    let got = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the helper was answered")
        .expect("a value, not a refusal");
    assert_eq!(got.0, SENTINEL, "the helper got exactly the value");
    assert_eq!(got.1, None, "the card keeps nothing: a one-off ask");
    assert_golden(
        "cards-secret-200.json",
        &normalise(&reply(200, &said), &volatile(&world)),
    );

    assert!(
        listed_card(addr, &model, &req_id).is_none(),
        "the settle closed the card"
    );
    let (status, said) = post_secret_raw(
        addr,
        json!({ "model": model, "req_id": req_id, "value": SENTINEL }),
    );
    assert_eq!(status, 404, "{said}");
    assert_eq!(error_word(&said), "stale", "{said}");
    assert!(rx.try_recv().is_err(), "one ask is answered once");
    assert_golden(
        "cards-secret-404-stale.json",
        &normalise(&reply(404, &said), &volatile(&world)),
    );
}

/// The sentinel appears in NONE of the places a person could read it back: every file the run
/// wrote, the log's replay to a resuming head, a snapshot to a new one, the notify pushes,
/// `GET /v1/cards`, a completion's stream, the model's own context, and head-api's stderr.
#[test]
fn a_secret_sent_through_the_card_route_is_written_down_nowhere() {
    use letibot_sessionlog::client::{HeadClient, Inbound};

    let _env = lock_env();
    let world = World::start("secleak", vec![Script::Text("the turn went on".into())]);
    expose(&world);
    let stderr = StderrCapture::start(world.dir.path());
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} owner\n"),
        "notify-secret-leak",
    );
    wait_until("the watch head attaches", || watch_attached(&world));
    let model = model_id(&world);
    let (req_id, rx) = ask_secret(&world, &sudo_want());
    wait_until("the value card is listed", || {
        listed_card(addr, &model, &req_id).is_some()
    });

    let (status, said) = post_secret_raw(
        addr,
        json!({ "model": model, "req_id": req_id, "value": SENTINEL }),
    );
    assert_eq!(status, 200, "{said}");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("delivered")
            .expect("given")
            .0,
        SENTINEL
    );

    // The completion that follows carries the conversation, and not the value.
    let (status, stream) = chat(addr, &model, "keep going");
    assert_eq!(status, 200, "{stream}");
    assert!(
        streamed_content(&sse_chunks(&stream)).contains("the turn went on"),
        "{stream}"
    );

    let hub = world.registry.get(&world.session).expect("the hub");
    let mut surfaces: Vec<(String, String)> = Vec::new();
    surfaces.push((
        "GET /v1/cards".into(),
        call(
            addr,
            "GET",
            &format!("{PATH_CARDS}?model={model}"),
            Some(TOKEN_A),
            None,
        )
        .1,
    ));
    surfaces.push(("the secret route's reply".into(), said));
    surfaces.push(("the completion stream".into(), stream));
    surfaces.push(("head-api's stderr".into(), stderr.text()));
    for env in hub.retained() {
        surfaces.push((
            format!("log event {}", env.seq),
            serde_json::to_string(&env.event).expect("serialisable"),
        ));
    }
    for item in hub.snapshot().items {
        surfaces.push((
            "a transcript item".into(),
            serde_json::to_string(&item).expect("serialisable"),
        ));
    }
    for (i, r) in world.fake.requests().iter().enumerate() {
        surfaces.push((format!("model request {i}"), r.clone()));
    }
    for got in stub.seen() {
        surfaces.push(("a notify push".into(), got.raw));
    }
    // A head attaching from the start gets the snapshot; one resuming gets the scrubbed replay.
    for since in [0u64, 1] {
        let (mut client, hello, reader) = HeadClient::attach(
            &world.socket,
            &world.session,
            since,
            "tui",
            "leak-check",
            Caps::default(),
        )
        .expect("attach");
        let (tx, frames) = std::sync::mpsc::channel();
        std::thread::spawn(move || letibot_sessionlog::client::pump(reader, tx));
        let mut said = match &hello {
            ServerFrame::Hello {
                snapshot: Some(s), ..
            } => serde_json::to_string(s).expect("serialisable"),
            other => serde_json::to_string(other).expect("serialisable"),
        };
        for _ in 0..10 {
            match frames.recv_timeout(Duration::from_millis(50)) {
                Ok(Inbound::Frame(frame)) => {
                    said.push_str(&serde_json::to_string(&frame).expect("serialisable"))
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let _ = client.detach();
        surfaces.push((format!("a head attaching at seq {since}"), said));
    }

    for (what, text) in &surfaces {
        assert!(
            !text.contains(SENTINEL),
            "the value is in {what}: {}",
            clip(text)
        );
    }
    let files = files_under(world.dir.path());
    assert!(files.len() > 3, "the run left no files to check: {files:?}");
    for path in &files {
        let bytes = std::fs::read(path).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        assert!(
            !text.contains(SENTINEL),
            "the value is in the file {}",
            path.display()
        );
    }
}

/// A value card is answered only at `/v1/cards/secret`. `refuse: true` settles it as
/// refused; a body that sends both, neither, or an over-long value is 400; the ordinary answer
/// route refuses it with `use_secret_route` and leaves the card open.
#[test]
fn a_value_card_is_answered_only_at_the_secret_route() {
    let _env = lock_env();
    let world = World::start("sec4", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let v = volatile(&world);

    // A refusal is a decision: the helper is woken with nothing, and the card goes.
    let (refused, rx) = ask_secret(&world, &sudo_want());
    wait_until("the first card is listed", || {
        listed_card(addr, &model, &refused).is_some()
    });
    let (status, said) = post_secret(addr, &model, &refused, json!({ "refuse": true }));
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["accepted"], true, "{said}");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).expect("answered"),
        None,
        "a refusal is sent as no value"
    );
    assert!(listed_card(addr, &model, &refused).is_none());

    // A named ask: kind `secret`, and the ask's own facts on the row.
    let (req_id, rx) = ask_secret(&world, &ssh_want());
    wait_until("the second card is listed", || {
        listed_card(addr, &model, &req_id).is_some()
    });
    let card = listed_card(addr, &model, &req_id).expect("the ask is on the dock");
    assert_eq!(card["kind"], "secret", "{card}");
    assert_eq!(card["masked"], true, "{card}");
    assert_eq!(card["title"], "the session wants a secret", "{card}");
    assert_eq!(card["key"], "ssh-id_ed25519", "{card}");
    assert_eq!(card["keep_ms"], 60_000, "{card}");
    assert_eq!(card["host"], "github.com", "{card}");
    assert_eq!(card["for_what"], "push the release tag", "{card}");

    let (status, said) = post_secret_raw(
        addr,
        json!({ "model": model, "req_id": req_id, "value": SENTINEL, "refuse": true }),
    );
    assert_eq!(status, 400, "{said}");
    assert!(said.contains("not both"), "{said}");
    assert_golden(
        "cards-secret-400-both.json",
        &normalise(&reply(400, &said), &v),
    );

    let (status, said) = post_secret_raw(addr, json!({ "model": model, "req_id": req_id }));
    assert_eq!(status, 400, "{said}");
    assert!(said.contains("required"), "{said}");
    assert_golden(
        "cards-secret-400-neither.json",
        &normalise(&reply(400, &said), &v),
    );

    let (status, said) = post_secret_raw(
        addr,
        json!({ "model": model, "req_id": req_id, "value": "x".repeat(4096) }),
    );
    assert_eq!(status, 400, "{said}");
    assert_eq!(error_word(&said), "value_too_long", "{said}");
    assert!(
        !said.contains("xxxx"),
        "the refused body is echoed back: {said}"
    );
    assert_golden(
        "cards-secret-400-too-long.json",
        &normalise(&reply(400, &said), &v),
    );

    // The ordinary door refuses it, and does not touch the ask.
    let (status, said) = answer_card(addr, &model, &req_id, json!({ "choice": 1 }));
    assert_eq!(status, 400, "{said}");
    assert_eq!(said["error"], "use_secret_route", "{said}");
    let (status, said) = answer_card(addr, &model, &req_id, json!({ "text": SENTINEL }));
    assert_eq!(status, 400, "{said}");
    assert_eq!(said["error"], "use_secret_route", "{said}");
    assert!(rx.try_recv().is_err(), "the wrong door answered the ask");
    assert!(
        listed_card(addr, &model, &req_id).is_some(),
        "a refused answer must leave the card open"
    );
    assert_golden(
        "cards-secret-400-answer.json",
        &normalise(
            &reply(400, &serde_json::to_string(&said).expect("json")),
            &v,
        ),
    );

    // And the right door still does, after all that.
    let (status, said) = post_secret(addr, &model, &req_id, json!({ "value": SENTINEL }));
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["accepted"], true, "{said}");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("answered")
            .expect("given")
            .0,
        SENTINEL
    );

    // A card that is not open at all is stale here too, not `use_secret_route`.
    let (status, said) = post_secret(addr, &model, &refused, json!({ "value": SENTINEL }));
    assert_eq!(status, 404, "{said}");
    assert_eq!(said["error"], "stale", "{said}");
}

/// `accepted` is the daemon's word, not this server's hope. The helper's connection went away
/// while its card stayed open, so nothing took the value: 200 `{"accepted": false}`.
#[test]
fn a_secret_for_a_helper_that_gave_up_is_not_accepted() {
    let _env = lock_env();
    let world = World::start("sec5", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (req_id, rx) = ask_secret(&world, &sudo_want());
    wait_until("the value card is listed", || {
        listed_card(addr, &model, &req_id).is_some()
    });
    drop(rx);

    let (status, said) = post_secret_raw(
        addr,
        json!({ "model": model, "req_id": req_id, "value": SENTINEL }),
    );
    assert_eq!(status, 200, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&said).expect("json")["accepted"],
        false,
        "nothing was waiting on the card: {said}"
    );
    assert!(
        listed_card(addr, &model, &req_id).is_none(),
        "a value that went nowhere still closes the card"
    );
    assert_golden(
        "cards-secret-200-late.json",
        &normalise(&reply(200, &said), &volatile(&world)),
    );
}

// ---------------------------------------------------------------------------
// The provider notice and the two read-only session routes: what a chip draws.
// ---------------------------------------------------------------------------

/// The tail every status read is addressed by, for the model id a chat uses.
fn status_path(model: &str) -> String {
    format!("/v1/sessions/{model}/status")
}

/// One provider trouble, as the daemon publishes it: `count` 1, nobody switched to.
fn trouble(kind: &str, model: &str, detail: &str) -> letibot_sessionlog::event::SessionEvent {
    letibot_sessionlog::event::SessionEvent::ProviderTrouble {
        kind: kind.into(),
        model: model.into(),
        detail: detail.into(),
        reset_ms: None,
        count: 1,
        switched_to: None,
    }
}

/// `GET /v1/sessions/{model}/status`: the seven facts a chip bar draws, owner-only, for a live
/// session with no trouble standing. Wrong method and an unknown model answer as elsewhere.
#[test]
fn the_status_route_answers_what_the_chips_draw() {
    let _env = lock_env();
    let world = World::start("status", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let path = status_path(&model);

    // Owner-only, like every route under `/v1/sessions/`.
    let (status, body) = call(addr, "GET", &path, Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "not_owner"
    );

    let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["state"], "idle", "{body}");
    assert!(
        !v["llm"].as_str().unwrap_or_default().trim().is_empty(),
        "the route answered with no model: {body}"
    );
    assert_eq!(v["mode"], "default", "{body}");
    for key in ["resident", "window", "cached_pct"] {
        assert!(
            v["ctx"][key].is_number(),
            "`ctx.{key}` is not a number: {body}"
        );
    }
    assert!(
        v["turn_id"].is_null(),
        "an idle session has no turn to name: {body}"
    );
    assert!(
        v["notice"].is_null(),
        "nothing has gone wrong in this world: {body}"
    );
    // The word the operator set, which they set nothing here, and no claim to state.
    assert_eq!(v["priority"]["set"], "auto", "{body}");
    assert!(v["priority"]["effective"].is_null(), "{body}");
    assert!(
        v["progress"].is_null(),
        "no turn is in flight, so nothing is in progress: {body}"
    );
    assert_golden(
        "status-200.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // A chat percent-encodes the `@` of `name@box`; the route answers the same session.
    let encoded = status_path(&model.replace('@', "%40"));
    let (status, body) = call(addr, "GET", &encoded, Some(TOKEN_A), None);
    assert_eq!(
        status, 200,
        "an encoded model id is the same session: {body}"
    );

    // The numbers follow the last measurement: after a turn the window it planned against and the
    // prompt it measured are the ones the chip is shown.
    let (status, said) = chat(addr, &model, "one turn");
    assert_eq!(status, 200, "{said}");
    let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["ctx"]["window"], 32_768,
        "the session's own window: {body}"
    );
    assert!(
        v["ctx"]["resident"].as_u64().unwrap_or_default() > 0,
        "a turn has answered and the prompt is still unmeasured: {body}"
    );

    // Wrong method, and a model no exposed session answers to.
    let (status, _) = call(addr, "POST", &path, Some(TOKEN_A), Some("{}"));
    assert_eq!(status, 405);
    let (status, body) = call(
        addr,
        "GET",
        &status_path("nobody@testbox"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
}

/// The model picker of a stored session no daemon answers for shows the stored model, marked not
/// live, rather than an error the chip would draw as its label.
#[test]
fn the_models_route_answers_a_stopped_session_from_its_stored_row() {
    let _env = lock_env();
    let world = World::start("modelsstop", vec![Script::Text("ok".into())]);
    expose(&world);
    const PARKED: &str = "s-head-parked-models";
    stored_session(&world, PARKED, "parked-models");
    Store::open(&world.store_path)
        .expect("the store")
        .set_remote_control(PARKED, true)
        .expect("expose the stored session");
    let addr = start_server(&world);
    let (status, body) = call(
        addr,
        "GET",
        "/v1/sessions/parked-models@testbox/models",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["current"], "glm", "{body}");
    assert_eq!(v["live"], false, "{body}");
    assert_eq!(v["models"][0]["current"], true, "{body}");
}

/// A session the store holds and exposes whose daemon no longer answers with it is `stopped`, not
/// gone: the chip has to say so. One with `/remote-control` off is no session a chat may read.
#[test]
fn the_status_route_says_a_stored_session_is_stopped() {
    let _env = lock_env();
    let world = World::start("statusstop", vec![Script::Text("ok".into())]);
    expose(&world);
    const PARKED: &str = "s-head-parked";
    stored_session(&world, PARKED, "parked-one");
    const OFF: &str = "s-head-private";
    stored_session(&world, OFF, "private-one");
    Store::open(&world.store_path)
        .expect("the store")
        .set_remote_control(PARKED, true)
        .expect("expose the stored session");
    let addr = start_server(&world);

    // Addressed the way `/v1/models` spells a live one: its title, then `@box`.
    let (status, body) = call(
        addr,
        "GET",
        &status_path("parked-one@testbox"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["state"], "stopped", "{body}");
    assert_eq!(v["llm"], "glm", "the row's own model: {body}");
    assert!(v["turn_id"].is_null(), "{body}");
    assert!(v["notice"].is_null(), "{body}");
    assert_golden(
        "status-stopped.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    let (status, _) = call(
        addr,
        "GET",
        &status_path("private-one@testbox"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(
        status, 404,
        "a session with `/remote-control` off is readable"
    );
}

/// While a turn runs the status says `running` and names the turn, from a head that attaches and
/// detaches while the completion's own head is still open.
#[test]
fn the_status_route_names_the_running_turn() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "statusrun",
        vec![Script::HoldAfterFirst {
            first: "held-open".into(),
            rest: vec![
                json!({"choices":[{"delta":{"content":"released"}}]}),
                json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
            ],
            gate: gate.clone(),
        }],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "held-open");
    assert!(head.contains("held-open"), "{head}");

    let (status, said) = call(addr, "GET", &status_path(&model), Some(TOKEN_A), None);
    assert_eq!(status, 200, "{said}");
    let v: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(v["state"], "running", "{said}");
    assert!(
        v["turn_id"].as_str().is_some_and(|t| !t.trim().is_empty()),
        "a running turn names itself: {said}"
    );

    gate.release();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).expect("the rest");
}

/// `last_turn` on the status body: the three figures the TUI header draws for the last finished
/// turn (`· 45 tok/s · 12.3s · 1k out`), so a chat's header and the terminal's agree. Absent - the
/// key, not a null - while nothing has finished: before the first turn and while one runs.
#[test]
fn the_status_route_carries_the_last_turns_figures() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "statusfigures",
        vec![Script::HoldAfterFirst {
            first: "held-open".into(),
            // The answer, its ending, and the provider's own count of it: 64 tokens out.
            rest: vec![
                json!({"choices":[{"delta":{"content":" and done"}}]}),
                json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":64}}),
            ],
            gate: gate.clone(),
        }],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let path = status_path(&model);

    let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(
        v.get("last_turn").is_none(),
        "no turn has finished, so there are no figures to carry: {body}"
    );

    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "say it slowly"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "held-open");
    assert!(head.contains("held-open"), "{head}");

    let (status, said) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{said}");
    let v: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(v["state"], "running", "{said}");
    assert!(
        v.get("last_turn").is_none(),
        "a turn still running has no last turn: {said}"
    );

    // Past the header's floor (250 ms of decode) so this is a round a rate can be drawn from.
    std::thread::sleep(std::time::Duration::from_millis(400));
    gate.release();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).expect("the rest");

    // The hub folds the ending in on its own thread, so give it the same grace the chat's own
    // stream had: the read below is the one a chat makes a moment after its turn ended.
    let mut v: Value = serde_json::Value::Null;
    for _ in 0..40 {
        let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        v = serde_json::from_str(&body).unwrap();
        if v.get("last_turn").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let lt = v
        .get("last_turn")
        .cloned()
        .unwrap_or_else(|| panic!("the turn finished and no figures came back: {v}"));
    assert_eq!(
        lt["out_tokens"], 64,
        "the provider's own count of the answer: {lt}"
    );
    let duration_ms = lt["duration_ms"]
        .as_u64()
        .unwrap_or_else(|| panic!("a round held past the floor has a duration: {lt}"));
    assert!(duration_ms >= 250, "the round was held for 400 ms: {lt}");
    let tok_per_s = lt["tok_per_s"]
        .as_f64()
        .unwrap_or_else(|| panic!("a round this big and this long has a rate: {lt}"));
    assert!(
        (tok_per_s - 64.0 * 1000.0 / duration_ms as f64).abs() < 0.5,
        "the rate is the answer over the decode: {tok_per_s} vs {lt}"
    );
}

/// `GET /v1/sessions/{model}/modes`: the three points a chat has words for, in widening order,
/// each with what it lets through unasked, and where this session stands among them.
#[test]
fn the_modes_route_lists_the_three_points_and_where_this_session_stands() {
    let _env = lock_env();
    let world = World::start("modes", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let path = format!("/v1/sessions/{model}/modes");

    let (status, body) = call(addr, "GET", &path, Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "not_owner"
    );

    let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let modes: Vec<&str> = v["modes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["mode"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        modes,
        vec!["default", "writes-allowed", "allow-all"],
        "the picker's ladder, narrowest first: {body}"
    );
    for m in v["modes"].as_array().unwrap() {
        assert!(
            !m["about"].as_str().unwrap_or_default().trim().is_empty(),
            "a point with no sentence beside it: {body}"
        );
    }
    assert_eq!(v["current"], "default", "{body}");
    assert_golden(
        "modes-200.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    let (status, _) = call(addr, "POST", &path, Some(TOKEN_A), Some("{}"));
    assert_eq!(status, 405);
    let (status, body) = call(
        addr,
        "GET",
        "/v1/sessions/nobody@testbox/modes",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
}

/// `POST /v1/sessions/{model}/visibility`: the page's word about whether a person is looking
/// at it, which is what the daemon's grace clock runs on. Owner-only; the word is required, and the
/// route waits for nothing back - the frame is the whole of the request.
#[test]
fn the_visibility_route_carries_whether_a_person_is_looking() {
    let _env = lock_env();
    let world = World::start("visibility", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let path = format!("/v1/sessions/{model}/visibility");

    let (status, body) = call(
        addr,
        "POST",
        &path,
        Some(TOKEN_B),
        Some(r#"{"visible":true}"#),
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "not_owner"
    );

    let (status, body) = call(
        addr,
        "POST",
        &path,
        Some(TOKEN_A),
        Some(r#"{"visible":true}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["visible"],
        true,
        "{body}"
    );
    assert_golden(
        "visibility-200.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // Hidden is the same shape, and the word that comes back is the word that was said.
    let (status, body) = call(
        addr,
        "POST",
        &path,
        Some(TOKEN_A),
        Some(r#"{"visible":false}"#),
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["visible"],
        false,
        "{body}"
    );

    // A body that does not say the word in a boolean is the caller's mistake, and nothing reaches
    // the daemon - a page that guesses `"yes"` is not a page saying it is hidden.
    for bad in ["{}", r#"{"visible":"yes"}"#, r#"{"visible":1}"#] {
        let (status, body) = call(addr, "POST", &path, Some(TOKEN_A), Some(bad));
        assert_eq!(status, 400, "`{bad}`: {body}");
        assert_eq!(
            serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
            "no_visible",
            "{body}"
        );
    }
    let (status, _) = call(addr, "POST", &path, Some(TOKEN_A), Some("not json"));
    assert_eq!(status, 400);

    // Nothing to read back, and no session to say the word to.
    let (status, _) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 405);
    let (status, body) = call(
        addr,
        "POST",
        "/v1/sessions/nobody@testbox/visibility",
        Some(TOKEN_A),
        Some(r#"{"visible":true}"#),
    );
    assert_eq!(status, 404, "{body}");
}

/// `/priority` from a chat head: the operator's word over the reading of who is looking,
/// written to the session's own row before it is said, so `GET …/status` reads it back after the
/// daemon that was asked has gone. `auto` gives the reading back - and with it a claim this server
/// can no longer state.
#[test]
fn the_priority_verb_sets_the_word_the_status_route_reads_back() {
    let _env = lock_env();
    let world = World::start("priority", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let run = format!("/v1/sessions/{model}/verb");
    let see = |path: &str| -> Value {
        let (status, body) = call(addr, "GET", path, Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };
    let status_path = format!("/v1/sessions/{model}/status");
    let run_line = |line: &str| -> Value {
        let (status, body) = call(
            addr,
            "POST",
            &run,
            Some(TOKEN_A),
            Some(&json!({ "line": line }).to_string()),
        );
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    };

    // Bare is the state, never a cycle: a person typing it to find out is not changing it.
    let v = run_line("/priority");
    assert_eq!(v["ok"], true, "{v}");
    assert!(v["text"].as_str().unwrap().contains("auto"), "{v}");

    for word in ["background", "interactive"] {
        let v = run_line(&format!("/priority {word}"));
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["text"].as_str().unwrap().contains(word), "{v}");
        let v = see(&status_path);
        assert_eq!(v["priority"]["set"], word, "{v}");
        // `effective` is the word the request carries, and the setting word `background` is not it:
        // the wire says `batch`.
        assert_eq!(
            v["priority"]["effective"],
            if word == "background" { "batch" } else { word },
            "{v}"
        );
    }

    // A word that names no setting is the daemon's no, and the row stands where it was.
    let v = run_line("/priority frontmost");
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(see(&status_path)["priority"]["set"], "interactive");

    // `auto` hands the reading back to the daemon, and this route stops claiming it.
    let v = run_line("/priority auto");
    assert_eq!(v["ok"], true, "{v}");
    let v = see(&status_path);
    assert_eq!(v["priority"]["set"], "auto", "{v}");
    assert!(v["priority"]["effective"].is_null(), "{v}");
}

/// A provider trouble that is a note rides the completion as one `letibot-notice` fence, on its
/// own markdown line, and the turn's own text carries on after it: the notice is said to the
/// person reading the chat and never into the model's context. The chat's list is the TUI's: a
/// stall is the retry row's to say, and the line that stands is the row's own.
#[test]
fn a_provider_trouble_rides_the_completion_and_never_ends_it() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "trouble",
        vec![
            Script::HoldAfterFirst {
                first: "before-the-trouble".into(),
                rest: vec![
                    json!({"choices":[{"delta":{"content":"after-the-trouble"}}]}),
                    json!({"choices":[{"delta":{},"finish_reason":"stop"}]}),
                ],
                gate: gate.clone(),
            },
            Script::Text("the-next-turn".into()),
        ],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
        "trouble-secret",
    );
    let model = model_id(&world);
    // The watch head is what keeps a line standing for the status route, so the checks below
    // read it, not a snapshot replayed before it attached.
    wait_until("the watch head attaches", || watch_attached(&world));
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{"role": "user", "content": "start a long turn"}],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "before-the-trouble");
    assert!(head.contains("before-the-trouble"), "{head}");
    let hub = world.registry.get(&world.session).expect("the hub");
    // The ladder's stall is the retry row's to say, as it is in the TUI: nothing rides the stream
    // for it. A spent account is a note beside the conversation, and it is.
    hub.publish(trouble(
        "stall",
        "glm/glm-5.4",
        "nothing came back for 90 seconds",
    ));
    hub.publish(trouble("quota", "glm/glm-5.4", "insufficient credit"));
    gate.release();
    let mut rest = Vec::new();
    stream
        .read_to_end(&mut rest)
        .expect("the rest of the stream");
    let all = format!("{head}{}", String::from_utf8_lossy(&rest));
    let (_, body) = all
        .split_once("\r\n\r\n")
        .expect("the headers, then the stream");
    let body = body.to_string();

    let chunks = sse_chunks(&body);
    let content = streamed_content(&chunks);
    let notice = fence_json(&content, "notice").expect("a letibot-notice fence, on its own line");
    assert_eq!(notice["level"], "error", "{notice}");
    assert_eq!(notice["code"], "provider_quota", "{notice}");
    assert_eq!(
        notice["text"], "glm/glm-5.4: insufficient credit",
        "{notice}"
    );
    assert!(notice["since_ms"].is_number(), "{notice}");
    assert!(
        content.contains("after-the-trouble"),
        "the notice ended the stream: {body}"
    );
    assert_eq!(
        chunks.last().expect("a final chunk")["choices"][0]["finish_reason"],
        "stop",
        "{body}"
    );
    assert!(body.contains("data: [DONE]"), "{body}");
    assert!(
        content.find("before-the-trouble").expect("the first text")
            < content.find("```letibot-notice").expect("the notice"),
        "the notice came after the text it was said during: {content}"
    );
    assert!(
        !content.contains("gone quiet"),
        "a stall is the retry row's to say: {content}"
    );
    assert_golden(
        "completion-trouble.sse",
        &normalise(&body, &volatile(&world)),
    );

    // The notice is the chat's, not the prompt's: what the model reads next carries none of it.
    let (status, said) = chat(addr, &model, "and now?");
    assert_eq!(status, 200, "{said}");
    assert!(
        streamed_content(&sse_chunks(&said)).contains("the-next-turn"),
        "{said}"
    );
    assert!(
        !world.fake.requests()[1].contains("letibot-notice")
            && !world.fake.requests()[1].contains("gone quiet"),
        "the notice entered the model's context: {}",
        world.fake.requests()[1]
    );

    // A note is said once and stands on no line: the chip is empty after the stream closed.
    let (status, said) = call(addr, "GET", &status_path(&model), Some(TOKEN_A), None);
    assert_eq!(status, 200, "{said}");
    let v: Value = serde_json::from_str(&said).unwrap();
    assert!(v["notice"].is_null(), "a note is no standing line: {said}");

    // The retry row is the line that stands, as it is on the TUI's screen: the chip reads it off
    // the status route until the endpoint answers again.
    let retry = |gone: bool| letibot_sessionlog::event::SessionEvent::ModelRetry {
        host: "api.glm.ai".into(),
        attempts: 2,
        said: "retrying: 2 attempts, 429 rate limited, 41s".into(),
        log: Vec::new(),
        ended: None,
        gone,
        next_ms: None,
    };
    hub.publish(retry(false));
    let standing = |addr: SocketAddr, model: &str| -> Option<Value> {
        let (status, said) = call(addr, "GET", &status_path(model), Some(TOKEN_A), None);
        assert_eq!(status, 200, "{said}");
        let v: Value = serde_json::from_str(&said).unwrap();
        (!v["notice"].is_null()).then(|| v["notice"].clone())
    };
    let mut notice = None;
    wait_until("the retry line to stand", || {
        notice = standing(addr, &model);
        notice.is_some()
    });
    let notice = notice.expect("the retry row stands");
    assert_eq!(notice["code"], "model_retry", "{notice}");
    assert_eq!(notice["level"], "warn", "{notice}");
    assert_eq!(
        notice["text"], "retrying: 2 attempts, 429 rate limited, 41s",
        "{notice}"
    );
    hub.publish(retry(true));
    wait_until("the retry line to come down", || {
        standing(addr, &model).is_none()
    });
}

/// One room line as the daemon's reader writes it: the wire type every notice reader parses.
fn room_line(seq: u64, room: &str, author: &str, text: &str) -> String {
    serde_json::from_value::<letibot_room::Message>(json!({
        "seq": seq, "ts": 10, "room": room, "author": author, "kind": "session",
        "text": text,
    }))
    .expect("a room message")
    .delivered(false, 4000)
}

/// The record's other rows ride the completion stream as a `row` event, in the shape
/// `GET …/history` spells them: a room message said while the turn ran arrives there with `of`
/// and its `messages`, not only on a reload, and what history replays is the same item.
#[test]
fn a_notice_injected_while_a_client_follows_rides_the_stream_as_a_row() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "noticerow",
        vec![
            Script::HoldAfterFirst {
                first: "before-the-notice".into(),
                rest: vec![
                    json!({"choices":[{"delta":{"tool_calls":[{
                        "index": 0,
                        "id": "call_read_1",
                        "function": { "name": "read", "arguments": "{\"path\":\"notes.txt\"}" },
                    }]}}]}),
                    json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
                    json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":9}}),
                ],
                gate: gate.clone(),
            },
            Script::Text("after-the-notice".into()),
        ],
    );
    std::fs::write(world.worktree.join("notes.txt"), "the first line\n").expect("the file");
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": "read the notes" }],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "before-the-notice");
    assert!(head.contains("before-the-notice"), "{head}");

    // The room's line arrives while the turn runs: the daemon appends it at the next step
    // boundary as an agent's `user` row, which history replays as a `notice`.
    let said = room_line(7, "host", "cc@rano", "gate is green");
    letibot_harnessd::room::wake::push_chat(
        &world.session,
        7,
        letibot_room::chat::Reach::Addressed,
        said.clone(),
    );
    gate.release();
    let mut rest = Vec::new();
    stream
        .read_to_end(&mut rest)
        .expect("the rest of the stream");
    let all = format!("{head}{}", String::from_utf8_lossy(&rest));
    let (_, streamed) = all
        .split_once("\r\n\r\n")
        .expect("the headers, then the stream");

    let rows = sse_rows(streamed);
    assert_eq!(
        rows.len(),
        1,
        "the prompt this stream sent is not echoed: {rows:#?}"
    );
    let row = &rows[0];
    assert_eq!(row["role"], "notice", "{row}");
    assert_eq!(row["of"], "room", "{row}");
    assert_eq!(
        row["messages"],
        json!([{"room": "host", "from": "cc@rano", "seq": 7, "text": "gate is green"}]),
        "{row}"
    );
    assert_eq!(row["text"], said, "{row}");
    assert!(row["seq"].is_u64(), "{row}");
    assert!(row["ts"].as_u64().is_some_and(|t| t > 0), "{row}");
    assert!(
        row["turn_id"]
            .as_str()
            .is_some_and(|t| t.starts_with(&format!("{}#t0#", world.session))),
        "{row}"
    );
    assert!(
        streamed_content(&sse_chunks(streamed)).contains("after-the-notice"),
        "the turn's answer still streams beside the row: {streamed}"
    );

    // The row the chat saw live is the row history replays, key for key.
    let page = wait_history(addr, &model, "after-the-notice");
    let replayed = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["role"] == "notice")
        .expect("the notice in history");
    assert_eq!(replayed, row, "the live row and the history row differ");
}

/// A prompt another head sent into the running turn is a row the model was sent, so it rides the
/// stream as `role: "user"` - the same item history replays. The prompt this completion sent is
/// the chat's own message and is not echoed.
#[test]
fn a_prompt_another_head_sends_rides_the_stream_as_a_user_row() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "userrow",
        vec![
            Script::HoldAfterFirst {
                first: "before-the-steer".into(),
                rest: vec![
                    json!({"choices":[{"delta":{"tool_calls":[{
                        "index": 0,
                        "id": "call_read_1",
                        "function": { "name": "read", "arguments": "{\"path\":\"notes.txt\"}" },
                    }]}}]}),
                    json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
                    json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":9}}),
                ],
                gate: gate.clone(),
            },
            Script::Text("after-the-steer".into()),
        ],
    );
    std::fs::write(world.worktree.join("notes.txt"), "the first line\n").expect("the file");
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let body = json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": "open the turn" }],
    })
    .to_string();
    let mut stream = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let head = read_until(&mut stream, "before-the-steer");
    assert!(head.contains("before-the-steer"), "{head}");

    // Another head types into the running turn, as the TUI does: one steering prompt.
    let (mut tui, _hello, _reader) = letibot_sessionlog::client::HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "tui-user-row",
        Caps::default(),
    )
    .expect("tui attach");
    tui.prompt_delivered(
        0,
        "typed in the terminal",
        Vec::new(),
        None,
        None,
        letibot_sessionlog::protocol::PromptDelivery::Steer,
    )
    .expect("steer");
    let hub = world.registry.get(&world.session).expect("the hub");
    wait_until("the steer reaches the hub", || {
        !hub.queued_prompts().is_empty()
    });
    gate.release();
    let mut rest = Vec::new();
    stream
        .read_to_end(&mut rest)
        .expect("the rest of the stream");
    let all = format!("{head}{}", String::from_utf8_lossy(&rest));
    let (_, streamed) = all
        .split_once("\r\n\r\n")
        .expect("the headers, then the stream");

    // The round's own offers are rows too, and not what this asks about.
    let mut rows = sse_rows(streamed);
    rows.retain(|r| r["of"] != "offer");
    assert_eq!(
        rows.len(),
        1,
        "the chat's own prompt is not echoed: {rows:#?}"
    );
    let row = &rows[0];
    assert_eq!(row["role"], "user", "{row}");
    assert_eq!(row["text"], "typed in the terminal", "{row}");
    assert!(row.get("of").is_none(), "a user row is not a notice: {row}");
    assert!(
        row["turn_id"]
            .as_str()
            .is_some_and(|t| t.starts_with(&format!("{}#t0#", world.session))),
        "{row}"
    );
    assert!(
        streamed_content(&sse_chunks(streamed)).contains("after-the-steer"),
        "the turn's answer still streams beside the row: {streamed}"
    );
}

/// A limit park is the notice a chip shows until its lift takes it down. The sentences are the
/// log's, so a chat head and the TUI's status row say one thing about one event.
#[test]
fn a_limit_park_stands_as_the_notice_and_its_lift_takes_it_down() {
    let _env = lock_env();
    let world = World::start("park", vec![Script::Text("ok".into())]);
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(
        &world,
        &stub,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
        "park-secret",
    );
    let model = model_id(&world);
    let hub = world.registry.get(&world.session).expect("the hub");
    wait_until("the watch head attaches", || watch_attached(&world));

    hub.warn(
        "limit_park",
        "glm/glm-5.4 said `rate limit exceeded`, so this session is parked until 07:15:00 UTC. \n\
         Nothing is lost.",
    );
    let (status, body) = call(addr, "GET", &status_path(&model), Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["notice"]["code"], "limit_park", "{body}");
    assert_eq!(v["notice"]["level"], "warn", "{body}");
    assert_eq!(
        v["notice"]["text"], "glm/glm-5.4 hit its limit - parked until 07:15:00 UTC",
        "{body}"
    );
    assert_eq!(v["notice"]["model"], "glm/glm-5.4", "{body}");
    assert!(v["notice"]["since_ms"].is_number(), "{body}");

    // A name the ladder skipped is said in the stream and then forgotten: the session is no less
    // in trouble for it, so the park neither comes down nor gives way to the remark.
    hub.warn(
        "model_fallback_skip",
        "`[fallback]` names `glm/glm-4.6` and this session cannot take it: no key for `glm`. \n\
         Trying the next name.",
    );
    let (status, body) = call(addr, "GET", &status_path(&model), Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["notice"]["code"], "limit_park",
        "a skip took the park down, or took its place: {body}"
    );

    // A move says who answers now: the notice names the model the chat is talking to.
    hub.warn(
        "model_fallback",
        "[fallback] glm/glm-5.4 reset 07:15:00 UTC is past wait_if_within 5m - on \n\
         deepseek/deepseek-flash until then.",
    );
    let (status, body) = call(addr, "GET", &status_path(&model), Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["notice"]["code"], "model_fallback", "{body}");
    assert_eq!(
        v["notice"]["text"],
        "glm/glm-5.4 hit its limit (resets 07:15:00 UTC) - now on deepseek/deepseek-flash",
        "{body}"
    );
    assert_eq!(v["notice"]["model"], "deepseek/deepseek-flash", "{body}");

    // The lift is the same line rewritten, as the TUI's notice above the composer is, and it
    // stands until a turn ends after it.
    hub.warn(
        "limit_resumed",
        "the limit on glm/glm-5.4 lifted, so the turn it stopped goes on",
    );
    let notice_of = |addr: SocketAddr, model: &str| -> Value {
        let (status, body) = call(addr, "GET", &status_path(model), Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["notice"].clone()
    };
    let mut notice = Value::Null;
    wait_until("the lift to rewrite the line", || {
        notice = notice_of(addr, &model);
        notice["code"] == "limit_resumed"
    });
    assert_eq!(notice["level"], "warn", "{notice}");
    assert_eq!(
        notice["text"], "glm/glm-5.4's limit lifted - the turn goes on",
        "{notice}"
    );

    // A turn that ended after the lift closes the line, as it does on the TUI's screen.
    hub.publish(letibot_sessionlog::event::SessionEvent::TurnEnded {
        turn_id: "t1".into(),
    });
    wait_until("the turn's end to take the line down", || {
        notice_of(addr, &model).is_null()
    });
}

// `POST /v1/sessions` opens a NEW session for the chat, in a folder `GET /v1/folders` lists
// and on a host `GET /v1/hosts` lists, through the chain `leticode_start` runs. The operator's
// own: a root under `librechat:<label>`, not a seat's package, and held by nobody.

/// `POST /v1/sessions` with a JSON body; the status and the parsed body.
fn start_session(addr: SocketAddr, token: &str, body: Value) -> (u16, Value) {
    let (status, text) = call(
        addr,
        "POST",
        head_api::PATH_SESSIONS,
        Some(token),
        Some(&body.to_string()),
    );
    let v: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{status} is not JSON ({e}): {text}"));
    (status, v)
}

/// The body of a start in the world's own folder on this box, with `more` over it.
fn start_body(world: &World, more: Value) -> Value {
    let mut body = json!({ "folder": world.worktree(), "host": "local" });
    for (key, value) in more.as_object().expect("an object of additions") {
        body[key] = value.clone();
    }
    body
}

/// The point a session was put at: the daemon's own `mode` settings row, read through a head of
/// its own. The store's `session_mode` row is no witness here - the scripted daemon's mode store
/// has no session db to write one to.
fn daemon_mode(world: &World, id: &str) -> String {
    use letibot_sessionlog::client::HeadClient;
    let (mut client, _hello, mut reader) = HeadClient::attach(
        &world.socket,
        id,
        0,
        "remote",
        "head-api-test",
        Caps::default(),
    )
    .expect("attach");
    client.settings().expect("ask for settings");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        match reader.read::<ServerFrame>() {
            Ok(ServerFrame::Settings { rows }) => {
                if let Some(mode) = rows.iter().find(|r| r.key == "mode") {
                    let _ = client.detach();
                    return mode.value.clone();
                }
            }
            Ok(_) => {}
            Err(why) => {
                panic!("the daemon closed the connection before `settings` for `{id}`: {why}")
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the daemon never answered `settings` for `{id}`"
        );
    }
}

/// Whether the session's transcript holds an assistant line containing `needle`.
fn session_assistant_said(world: &World, id: &str, needle: &str) -> bool {
    world.registry.get(id).is_some_and(|hub| {
        hub.snapshot().items.iter().any(|i| {
            matches!(
                &i.item,
                Some(letibot_transcript::TranscriptItem::Assistant { text, .. })
                    if text.contains(needle)
            )
        })
    })
}

/// The speaker the session's record gives a user line of exactly `text`.
fn speaker_of(world: &World, id: &str, text: &str) -> Option<letibot_transcript::Speaker> {
    world
        .registry
        .get(id)?
        .snapshot()
        .items
        .iter()
        .find_map(|i| match &i.item {
            Some(letibot_transcript::TranscriptItem::User { parts, speaker }) => {
                let said = parts
                    .iter()
                    .filter_map(|p| match p {
                        letibot_transcript::UserPart::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                (said == text).then(|| speaker.clone())
            }
            _ => None,
        })
}

/// The sessions the store holds besides the world's own and its daemon's review queue, which the
/// daemon opens on an idle pass of its own: what a start opened.
fn opened_ids(world: &World) -> Vec<String> {
    Store::open(&world.store_path)
        .expect("the store")
        .list_sessions()
        .expect("the rows")
        .into_iter()
        .map(|s| s.id)
        .filter(|id| id != &world.session && !letibot_sessionlog::is_gatekeeper_session(id))
        .collect()
}

/// The id of the one session a start opened.
fn opened_besides(world: &World) -> String {
    let ids = opened_ids(world);
    assert_eq!(ids.len(), 1, "one session was opened: {ids:?}");
    ids[0].clone()
}

#[test]
fn a_session_is_started_from_the_chat_idle_exposed_and_addressable() {
    let _env = lock_env();
    let world = World::start("start", vec![Script::Text("started ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let (status, row) = start_session(addr, TOKEN_A, start_body(&world, json!({})));
    assert_eq!(status, 201, "{row}");
    let id = row["id"].as_str().expect("the id").to_string();
    assert_ne!(
        id, world.session,
        "a session of its own, not the daemon's first"
    );
    // The row as `GET /v1/sessions` spells one, and live: the answer is not a promise.
    assert_eq!(row["workspace"], world.worktree(), "{row}");
    assert_eq!(row["host"], "local", "{row}");
    assert_eq!(row["live"], true, "{row}");
    assert_eq!(row["state"], "idle", "no prompt, so nothing runs: {row}");
    assert_eq!(row["open_cards"], 0, "{row}");
    assert_eq!(
        row["model_id"],
        format!("{}@{HOST}", letibot_sessionlog::registry::short_id(&id)),
        "the row as `/v1/models` names it: {row}"
    );
    assert_eq!(row["remote_control"], true, "a chat may talk to it: {row}");
    // With no point named, the session opens at `leticode_start`'s own default.
    assert_eq!(
        daemon_mode(&world, &id),
        "writes allowed",
        "the point a start opens at when none is named"
    );
    assert_golden(
        "sessions-start-201.json",
        &normalise(
            &reply(status, &row.to_string()),
            &Volatile {
                session: id.clone(),
                title: String::new(),
                workspace: world.worktree(),
            },
        ),
    );

    // Chat-addressable at once: `/v1/models` lists it, and `GET /v1/sessions` spells the same row.
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let listed: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["session_id"].as_str())
        .collect();
    assert!(listed.contains(&id.as_str()), "{body}");
    let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let same = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id)
        .expect("the started session is listed");
    for key in [
        "title",
        "llm",
        "model_id",
        "workspace",
        "host",
        "live",
        "remote_control",
        "open_cards",
    ] {
        assert_eq!(same[key], row[key], "{key}: {same} against {row}");
    }

    // A completion addresses it by the model id the row gave, and reads the session's answer.
    let (status, body) = call(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(
            &json!({
                "model": row["model_id"],
                "messages": [{"role": "user", "content": "hello new one"}],
            })
            .to_string(),
        ),
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("started ok"), "{body}");
    // The start itself sent nothing: the completion's line is the session's first turn.
    let requests = world.fake.requests();
    let first = requests.first().expect("a provider request");
    assert!(
        first.contains("hello new one"),
        "the start with no prompt ran no turn: {requests:?}"
    );

    // The operator's own: a root, of origin `operator`, that nobody's seat holds - and the row
    // says which chat opened it.
    let store = Store::open(&world.store_path).expect("the store");
    let stored = store.session(&id).unwrap().unwrap();
    assert_eq!(stored.parent_session_id, None, "{stored:?}");
    assert_eq!(stored.origin.as_deref(), Some("operator"), "{stored:?}");
    assert_eq!(
        store.session_starter(&id).unwrap().as_deref(),
        Some("librechat:alice"),
        "the starter is the chat that asked"
    );
}

#[test]
fn a_started_session_takes_its_prompt_as_a_turn_and_its_point() {
    let _env = lock_env();
    let world = World::start(
        // A short tag: the socket's path must stay under SUN_LEN.
        "stprompt",
        vec![
            Script::Text("prompted ok".into()),
            Script::Text("second ok".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let (status, row) = start_session(
        addr,
        TOKEN_A,
        start_body(
            &world,
            json!({ "mode": "read-only", "prompt": "say prompted ok" }),
        ),
    );
    assert_eq!(status, 201, "{row}");
    let id = row["id"].as_str().expect("the id").to_string();
    assert_ne!(id, world.session, "{row}");
    assert_eq!(row["live"], true, "{row}");
    assert_eq!(row["remote_control"], true, "{row}");
    assert_eq!(
        row["workspace"],
        world.worktree(),
        "the session is in the folder the chat chose: {row}"
    );

    // The prompt is the session's first turn, sent as a completion sends one: the operator's own
    // row under the chat's identity, and a turn on the provider.
    wait_until("the prompt reached the provider", || {
        world
            .fake
            .requests()
            .iter()
            .any(|r| r.contains("say prompted ok"))
    });
    assert_eq!(
        speaker_of(&world, &id, "say prompted ok"),
        Some(letibot_transcript::Speaker::Operator),
        "a chat's prompt is the operator's row, not an agent's"
    );
    // The point was put on the session before the prompt, as a start does.
    assert_eq!(
        daemon_mode(&world, &id),
        "read-only",
        "the point asked for: {row}"
    );

    // A completion reaches the new session by the model id the row gave, and reads its answer.
    wait_until("the first turn answered", || {
        session_assistant_said(&world, &id, "prompted ok")
    });
    let (status, body) = call(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(
            &json!({
                "model": row["model_id"],
                "messages": [{"role": "user", "content": "and now?"}],
            })
            .to_string(),
        ),
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("second ok"), "{body}");
    assert!(
        world.fake.requests().iter().any(|r| r.contains("and now?")),
        "the completion reached the new session: {:?}",
        world.fake.requests()
    );
}

#[test]
fn a_start_refuses_a_folder_or_host_not_on_the_lists() {
    let _env = lock_env();
    let world = World::start("startbad", vec![Script::Text("never sent".into())]);
    expose(&world);
    let addr = start_server(&world);
    let rows = || opened_ids(&world).len();
    // A folder `GET /v1/folders` does not list, and one that is on disk but holds no session.
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": "/nowhere/at-all", "host": "local" }),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "unknown_folder", "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("/nowhere/at-all"),
        "{v}"
    );
    assert_golden(
        "sessions-start-400-folder.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
    // A path the box has that is no directory.
    let elsewhere = world.dir.path().join("elsewhere");
    std::fs::write(&elsewhere, "a file").unwrap();
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": elsewhere.display().to_string(), "host": "local" }),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "unknown_folder", "{v}");
    let (status, v) = start_session(addr, TOKEN_A, json!({ "host": "local" }));
    assert_eq!(status, 400, "a start names its folder: {v}");
    assert_eq!(v["error"]["code"], "unknown_folder", "{v}");

    // A host `GET /v1/hosts` does not list: the operator's file declares lab2x1 and lab3x1.
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": world.worktree(), "host": "nowhere" }),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "unknown_host", "{v}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("nowhere"),
        "{v}"
    );
    assert_golden(
        "sessions-start-400-host.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
    let (status, v) = start_session(addr, TOKEN_A, json!({ "folder": world.worktree() }));
    assert_eq!(status, 400, "a start names its host: {v}");
    assert_eq!(v["error"]["code"], "unknown_host", "{v}");

    // Bodies that cannot be read, refused before anything is looked up.
    let (status, body) = call(
        addr,
        "POST",
        head_api::PATH_SESSIONS,
        Some(TOKEN_A),
        Some("not json"),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "invalid_request",
        "{body}"
    );
    let (status, v) = start_session(addr, TOKEN_A, json!([]));
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "invalid_request", "{v}");
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": world.worktree(), "host": "local", "prompt": 7 }),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "invalid_request", "{v}");

    assert_eq!(rows(), 0, "nothing was started");
    assert!(
        world.fake.requests().is_empty(),
        "no prompt was sent: {:?}",
        world.fake.requests()
    );
}

#[test]
fn a_non_owner_cannot_start_a_session() {
    let _env = lock_env();
    let world = World::start("startown", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let (status, v) = start_session(addr, TOKEN_B, start_body(&world, json!({})));
    assert_eq!(status, 403, "{v}");
    assert_eq!(v["error"]["code"], "not_owner", "{v}");
    // The refusal the lists answer, to the byte.
    assert_golden(
        "sessions-403-not-owner.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
    let (status, _) = call(addr, "POST", head_api::PATH_SESSIONS, None, Some("{}"));
    assert_eq!(status, 401, "no token");
    let (status, _) = call(
        addr,
        "PUT",
        head_api::PATH_SESSIONS,
        Some(TOKEN_A),
        Some("{}"),
    );
    assert_eq!(
        status, 405,
        "a session is started by POST and listed by GET"
    );
    assert_eq!(
        opened_ids(&world),
        Vec::<String>::new(),
        "nothing was started"
    );
}

#[test]
fn a_start_the_chain_refuses_is_502_with_its_own_sentence() {
    let _env = lock_env();
    let world = World::start("startfail", vec![Script::Text("never sent".into())]);
    expose(&world);
    let addr = start_server(&world);
    let rows = || opened_ids(&world).len();

    // A point this build does not have: refused by the start chain before anything exists, and
    // said in its own words under one code.
    let (status, v) = start_session(addr, TOKEN_A, start_body(&world, json!({ "mode": "yolo" })));
    assert_eq!(status, 502, "{v}");
    assert_eq!(v["error"]["code"], "start_failed", "{v}");
    let said = v["error"]["message"].as_str().unwrap();
    assert!(
        said.contains("nothing was started") && said.contains("yolo"),
        "{said}"
    );
    assert_golden(
        "sessions-start-502.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
    assert_eq!(rows(), 0, "nothing was opened");

    // A host another machine is: the folder's daemon runs here and says so itself - where its
    // tools run, that nothing was joined, and what was asked for.
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": world.worktree(), "host": "lab2x1" }),
    );
    assert_eq!(status, 502, "{v}");
    assert_eq!(v["error"]["code"], "start_failed", "{v}");
    let said = v["error"]["message"].as_str().unwrap();
    assert!(
        said.contains("its tools run on this box")
            && said.contains("lab2x1")
            && said.contains("Nothing was started"),
        "{said}"
    );
    assert_eq!(rows(), 0, "nothing was joined");

    // A model this box cannot answer to.
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        start_body(&world, json!({ "model": "no-such-door/nope" })),
    );
    assert_eq!(status, 502, "{v}");
    assert_eq!(v["error"]["code"], "start_failed", "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no-such-door"),
        "{v}"
    );
    assert_eq!(rows(), 0, "nothing was opened");
    assert!(
        world.fake.requests().is_empty(),
        "no prompt was sent: {:?}",
        world.fake.requests()
    );
}

/// `allow-all` is the one point a start cannot put on a session for a chat: it needs a person's
/// yes in a head, and the daemon's own sentence says so. The session it opened stays at the
/// daemon's own point, unexposed, and nothing ran.
#[test]
fn allow_all_from_a_chat_is_refused_by_the_daemon() {
    let _env = lock_env();
    let world = World::start("stallow", vec![Script::Text("never sent".into())]);
    expose(&world);
    let addr = start_server(&world);
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        start_body(
            &world,
            json!({ "mode": "allow-all", "prompt": "do everything" }),
        ),
    );
    assert_eq!(status, 502, "{v}");
    assert_eq!(v["error"]["code"], "start_failed", "{v}");
    let said = v["error"]["message"].as_str().unwrap();
    assert!(
        said.contains("no head to confirm on") && said.contains("allow-all"),
        "{said}"
    );
    // The daemon's sentence names the session it opened, which the caller is owed.
    let id = opened_besides(&world);
    assert!(said.contains(&id), "{said}");
    assert_golden(
        "sessions-start-502-consent.json",
        &normalise(
            &reply(status, &v.to_string()),
            &Volatile {
                session: id.clone(),
                title: String::new(),
                workspace: world.worktree(),
            },
        ),
    );
    assert_ne!(
        daemon_mode(&world, &id),
        "allow-all",
        "the point nobody consented to was not applied"
    );
    assert!(
        head_api::exposed(&world.store_path, &world.rundir, HOST)
            .expect("exposed rows")
            .iter()
            .all(|r| r.session_id != id),
        "a start that failed exposed nothing"
    );
    assert!(
        world.fake.requests().is_empty(),
        "no prompt was sent: {:?}",
        world.fake.requests()
    );
}

// ---------------------------------------------------------------------------
// The delivery lanes. `steer` joins the running turn and says so in its
// stream; `queue` - the default - waits behind it, and the queue itself is a
// readable, retractable list.
// ---------------------------------------------------------------------------

/// A turn held in its first round until `gate` opens, then one tool call and the turn's answer.
/// The gate, not a slow command, keeps the turn running: this world's seat has no shell. The round
/// speaks before it holds, so a line sent meanwhile takes its lane - see [`wait_output`].
fn held_tool_turn(gate: &Gate) -> Vec<Script> {
    vec![
        Script::HoldAfterFirst {
            first: "held-open".into(),
            rest: vec![
                json!({"choices":[{"delta":{"tool_calls":[{
                    "index": 0,
                    "id": "call_glob_1",
                    "function": { "name": "glob", "arguments": "{\"pattern\":\"*.none\"}" },
                }]}}]}),
                json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            ],
            gate: gate.clone(),
        },
        Script::Text("first-turn-answer".into()),
    ]
}

/// A chat body with an explicit lane; `None` sends no `delivery` field at all.
fn chat_lane_body(model: &str, text: &str, delivery: Option<&str>) -> String {
    let mut body = json!({
        "model": model,
        "stream": true,
        "messages": [{ "role": "user", "content": text }],
    });
    if let Some(d) = delivery {
        body["delivery"] = json!(d);
    }
    body.to_string()
}

/// Wait until the exposed session reports a running turn, and return that turn's id: the fence
/// under test must name exactly this turn.
fn wait_running_turn(addr: SocketAddr, model: &str) -> String {
    let path = format!("/v1/sessions/{model}/status");
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).expect("status json");
        if v["state"] == "running" && v["turn_id"].is_string() {
            return v["turn_id"].as_str().expect("the turn id").to_string();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the turn never reported itself running: {body}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Wait until the running round has produced output: before that a line joins the request instead of
/// taking its lane.
fn wait_output(world: &World) {
    let hub = world.registry.get(&world.session).expect("the session");
    letibot_sessionlog::testing::wait_until("the round's first output", || {
        hub.snapshot().turn.is_some_and(|t| !t.text.is_empty())
    });
}

/// A chat line that names no lane, sent before the round has produced anything, is asked at once:
/// the request is cut and sent again with both lines, and nothing is ever queued.
#[test]
fn a_line_sent_in_the_prefill_is_asked_at_once_and_never_queued() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "prefillline",
        vec![
            Script::HoldAfterFirst {
                first: String::new(),
                rest: vec![json!({"choices":[{"delta":{"content":"the-cut-answer"}}]})],
                gate: gate.clone(),
            },
            Script::Text("both-lines-answered".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let post = |text: &str| {
        request(
            addr,
            "POST",
            PATH_CHAT,
            Some(TOKEN_A),
            Some(&chat_lane_body(&model, text, None)),
        )
    };
    let first = post("FIRST-LINE");
    wait_running_turn(addr, &model);
    let second = post("SECOND-LINE");
    let hub = world.registry.get(&world.session).expect("the session");
    letibot_sessionlog::testing::wait_until("the second line's row", || {
        let snap = hub.snapshot();
        snap.items.iter().any(|i| {
            i.item
                .as_ref()
                .is_some_and(|i| letibot_sessionlog::view::body_of(i).contains("SECOND-LINE"))
        })
    });
    assert!(
        queue_rows(addr, &model).is_empty(),
        "the line is not queued"
    );
    // The fake serves one connection at a time: the re-ask waits behind the request that was cut.
    gate.release();
    for stream in [first, second] {
        let (status, body) = read_all(stream);
        assert_eq!(status, 200, "{body}");
        let content = streamed_content(&sse_chunks(&body));
        assert!(content.contains("both-lines-answered"), "{content}");
        assert!(!content.contains("the-cut-answer"), "{content}");
    }
    let requests = world.fake.requests();
    assert_eq!(requests.len(), 2, "cut once and asked again once");
    assert!(!requests[0].contains("SECOND-LINE"));
    assert!(requests[1].contains("FIRST-LINE") && requests[1].contains("SECOND-LINE"));
}

/// `GET /v1/sessions/{model}/queue` as the owner: the waiting rows.
fn queue_rows(addr: SocketAddr, model: &str) -> Vec<Value> {
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/queue"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).expect("queue json");
    v["queued"].as_array().expect("a queued array").clone()
}

/// The queue read is the deterministic sync that a row has joined: poll until it holds `want`
/// rows and return them.
fn wait_queue_len(addr: SocketAddr, model: &str, want: usize) -> Vec<Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let rows = queue_rows(addr, model);
        if rows.len() == want {
            return rows;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the queue never held {want} rows: {rows:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Wait until the daemon has the prompt that carries `marker`. The journal, not the queue: a round
/// takes a steer off the queue at once, and the journal keeps it until the turn stores its row.
fn wait_prompt_held(world: &World, marker: &str) {
    letibot_sessionlog::testing::wait_until("the daemon to hold the steer", || {
        Store::open(&world.store_path)
            .and_then(|s| s.queued_prompts(&world.session))
            .is_ok_and(|rows| rows.iter().any(|p| p.text.contains(marker)))
    });
}

/// A steer with a turn running joins it: the fence is the steer stream's first paragraph and
/// names the running turn, the marker reaches the model inside that same turn, and no second
/// turn opens - the total is exactly the two rounds of the first one.
#[test]
fn a_steer_joins_the_running_turn_and_says_so_first() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start("steerin", held_tool_turn(&gate));
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let first = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "open a long turn", None)),
    );
    let turn_id = wait_running_turn(addr, &model);
    wait_output(&world);
    let steer = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(
            &model,
            "STEER-MARKER and also this",
            Some("steer"),
        )),
    );
    wait_prompt_held(&world, "STEER-MARKER");
    gate.release();
    let (status, body) = read_all(steer);
    assert_eq!(status, 200, "{body}");
    let (first_status, first_body) = read_all(first);
    assert_eq!(first_status, 200);

    let content = streamed_content(&sse_chunks(&body));
    let block = fence_json(&content, "delivery")
        .expect("the steer stream opens with a letibot-delivery fence");
    assert_eq!(block["version"], 1, "{block}");
    assert_eq!(block["delivery"], "steer", "{block}");
    assert_eq!(
        block["turn_id"],
        turn_id.as_str(),
        "the fence names the turn the prompt joined"
    );
    assert!(
        content.starts_with("```letibot-delivery"),
        "the fence is the stream's first paragraph: {content}"
    );

    // The turn swallowed it whole: the marker rides the running turn's second round, and the
    // total stays two - a fallback to its own turn would have added a third request.
    let requests = world.fake.requests();
    assert_eq!(requests.len(), 2, "the steer opened no turn of its own");
    assert!(
        !requests[0].contains("STEER-MARKER"),
        "the marker was not in the round that was already out"
    );
    assert!(
        requests[1].contains("STEER-MARKER"),
        "the running turn read the steer at its step boundary"
    );
    let first_content = streamed_content(&sse_chunks(&first_body));
    assert!(
        first_content.contains("first-turn-answer"),
        "{first_content}"
    );
    assert!(
        !first_content.contains("letibot-delivery"),
        "the fence belongs to the steer's stream, not to the turn's: {first_content}"
    );
    // The call's own line is the turn's, and other goldens pin it.
    let events: String = body
        .split_inclusive("\n\n")
        .filter(|e| !e.contains("```letibot-tool"))
        .collect();
    assert_golden(
        "completion-steer.sse",
        &normalise(&events, &volatile(&world)),
    );
}

/// The default lane waits: while the turn runs the row sits on the queue - listed, previewed,
/// timestamped - then runs as its own turn, and the running turn never saw it.
#[test]
fn a_queued_prompt_waits_behind_the_turn_then_runs_as_its_own() {
    let _env = lock_env();
    let gate = Gate::new();
    let mut script = held_tool_turn(&gate);
    script.push(Script::Text("queued-turn-answer".into()));
    let world = World::start("queuewait", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let first = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "open a long turn", None)),
    );
    wait_running_turn(addr, &model);
    wait_output(&world);
    let second = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "QUEUED-MARKER next\nplease", None)),
    );
    let rows = wait_queue_len(addr, &model, 1);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        rows[0]["text_preview"], "QUEUED-MARKER next please",
        "the preview is the prompt on one line: {}",
        rows[0]
    );
    assert!(
        rows[0]["id"].as_str().unwrap_or_default().starts_with('h'),
        "the row answers to its head's id: {}",
        rows[0]
    );
    assert!(rows[0]["ts"].is_number(), "{}", rows[0]);
    let (q_status, q_body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/queue"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(q_status, 200);
    assert_golden(
        "queue-list-200.json",
        &reply(200, &normalise(&q_body, &volatile(&world))),
    );

    gate.release();
    let (first_status, first_body) = read_all(first);
    assert_eq!(first_status, 200);
    assert!(streamed_content(&sse_chunks(&first_body)).contains("first-turn-answer"));
    let (second_status, second_body) = read_all(second);
    assert_eq!(second_status, 200);
    let second_content = streamed_content(&sse_chunks(&second_body));
    assert!(
        second_content.contains("queued-turn-answer"),
        "{second_content}"
    );
    assert!(
        !second_content.contains("letibot-delivery"),
        "a queued prompt says nothing about its lane: {second_content}"
    );
    let requests = world.fake.requests();
    assert_eq!(
        requests.len(),
        3,
        "the row ran as its own turn after the first"
    );
    assert!(
        !requests[1].contains("QUEUED-MARKER"),
        "the running turn did not swallow the queued row"
    );
    assert!(
        requests[2].contains("QUEUED-MARKER"),
        "the row reached the model only in its own turn"
    );
    assert!(
        queue_rows(addr, &model).is_empty(),
        "a row that started is not queued"
    );
}

/// A named take-back before the turn: 200 with the id, the row never reaches the model, and the
/// completion that queued it closes on its first-token patience with a notice saying the prompt
/// never started a turn.
#[test]
fn a_queued_row_taken_back_before_its_turn_never_reaches_the_model() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start("queueback", held_tool_turn(&gate));
    expose(&world);
    // A short patience: the withdrawn stream must close fast, not on the two-minute default.
    let addr = start_server_patience(&world, Some(Duration::from_secs(4)));
    let model = model_id(&world);
    let first = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "open a long turn", None)),
    );
    wait_running_turn(addr, &model);
    wait_output(&world);
    let second = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "WITHDRAWN-MARKER never", None)),
    );
    let rows = wait_queue_len(addr, &model, 1);
    let id = rows[0]["id"].as_str().expect("a row id").to_string();
    let (status, body) = call(
        addr,
        "DELETE",
        &format!("/v1/sessions/{model}/queue/{id}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).expect("withdraw json");
    assert_eq!(v["withdrawn"], id.as_str(), "{v}");
    assert_golden(
        "queue-withdraw-200.json",
        &reply(200, &normalise(&body, &volatile(&world))),
    );

    gate.release();
    let (first_status, first_body) = read_all(first);
    assert_eq!(first_status, 200);
    assert!(streamed_content(&sse_chunks(&first_body)).contains("first-turn-answer"));
    // The queued stream gets no turn and never spoke a token, so it closes on the first-token
    // deadline with a notice saying the prompt has not started a turn.
    let (second_status, second_body) = read_all(second);
    assert_eq!(second_status, 200, "{second_body}");
    let second_content = streamed_content(&sse_chunks(&second_body));
    let notice = fence_json(&second_content, "notice").expect("a letibot-notice fence");
    assert_eq!(notice["code"], "completion_no_reply", "{second_content}");
    assert!(
        notice["text"]
            .as_str()
            .unwrap_or_default()
            .contains("has not started a turn"),
        "{second_content}"
    );
    assert!(
        !second_body.contains("no-script-answer"),
        "the withdrawn row never started a turn: {second_body}"
    );
    let requests = world.fake.requests();
    assert_eq!(
        requests.len(),
        2,
        "the withdrawn row never reached the model"
    );
    assert!(
        !requests.iter().any(|r| r.contains("WITHDRAWN-MARKER")),
        "the withdrawn row never reached the model"
    );
}

/// The row whose turn started is not queued: the take-back refuses it by name with 404, and the
/// prompt runs anyway as its own turn.
#[test]
fn a_row_whose_turn_started_is_not_queued() {
    let _env = lock_env();
    let gate = Gate::new();
    let mut script = held_tool_turn(&gate);
    script.push(Script::Text("queued-turn-answer".into()));
    let world = World::start("queuelate", script);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let first = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "open a long turn", None)),
    );
    wait_running_turn(addr, &model);
    wait_output(&world);
    let second = request(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "QUEUED-MARKER next", None)),
    );
    let id = wait_queue_len(addr, &model, 1)[0]["id"]
        .as_str()
        .expect("a row id")
        .to_string();
    // Let the turn end: the row starts, and from that moment it is not queued.
    gate.release();
    let (first_status, _) = read_all(first);
    assert_eq!(first_status, 200);
    wait_queue_len(addr, &model, 0);
    let (status, body) = call(
        addr,
        "DELETE",
        &format!("/v1/sessions/{model}/queue/{id}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("not_queued"), "{body}");
    assert_golden(
        "queue-withdraw-404.json",
        &reply(404, &normalise(&body, &volatile(&world))),
    );
    let (second_status, second_body) = read_all(second);
    assert_eq!(second_status, 200);
    assert!(
        streamed_content(&sse_chunks(&second_body)).contains("queued-turn-answer"),
        "the started row ran anyway: {second_body}"
    );
}

/// The queue routes are the owner's own: a valid non-owner token is 403 on both, and no token
/// at all is 401 - the same refusals the lists give.
#[test]
fn the_queue_routes_are_the_owners_own() {
    let _env = lock_env();
    let world = World::start("queueauth", vec![Script::Text("x".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    for method in ["GET", "DELETE"] {
        let path = format!("/v1/sessions/{model}/queue/h1-1");
        let path = if method == "GET" {
            format!("/v1/sessions/{model}/queue")
        } else {
            path
        };
        let (status, body) = call(addr, method, &path, Some(TOKEN_B), None);
        assert_eq!(status, 403, "{method} {path}: {body}");
        assert!(body.contains("not_owner"), "{body}");
        let (status, _) = call(addr, method, &path, None, None);
        assert_eq!(status, 401, "{method} {path} without a token");
    }
}

/// The lane field refuses by name: an unknown word and a lane on a follow are both 400, and
/// neither sends anything.
#[test]
fn the_delivery_field_refuses_by_name() {
    let _env = lock_env();
    // A short tag: the daemon's socket path must stay under SUN_LEN.
    let world = World::start("dlv400", vec![Script::Text("x".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = call(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "sideways", Some("sideways"))),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("unknown_delivery"), "{body}");
    let follow = json!({
        "model": model,
        "stream": true,
        "delivery": "steer",
        "letibot": { "follow": true },
    })
    .to_string();
    let (status, body) = call(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&follow));
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("delivery_needs_prompt"), "{body}");
    assert!(
        world.fake.requests().is_empty(),
        "no prompt was sent: {:?}",
        world.fake.requests()
    );
}

/// A steer on an idle session is a plain completion: the prompt opens its own turn, and with
/// no running turn to join there is no fence - nothing was joined.
#[test]
fn a_steer_on_an_idle_session_answers_without_a_fence() {
    let _env = lock_env();
    let world = World::start("steeridle", vec![Script::Text("steer-answer".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = call(
        addr,
        "POST",
        PATH_CHAT,
        Some(TOKEN_A),
        Some(&chat_lane_body(&model, "steer while idle", Some("steer"))),
    );
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    assert!(content.contains("steer-answer"), "{content}");
    assert!(
        !content.contains("letibot-delivery"),
        "idle steer joined nothing, so it names no turn: {content}"
    );
    assert_eq!(world.fake.requests().len(), 1);
}

// ─────────────────────────── the box's rooms, for a chat ───────────────────────────────

/// The box's room coordinator, for these tests only: the real one, on its own socket in a temp
/// directory. Nothing in this file opens the box's live room.
struct Coordinator {
    dir: world::TempDir,
    server: letibot_room::server::Server,
}

impl Coordinator {
    fn start(tag: &str) -> Coordinator {
        let dir = world::TempDir::new(tag);
        let server =
            letibot_room::server::Server::serve(&Self::path(&dir), letibot_room::Room::new())
                .expect("a coordinator on the test socket");
        // A fixed seat host, so a seat id is the same string on every box the suite runs on. The
        // bridge mints its ids from the host file in the data dir, so that is pinned to match.
        let _ = server.with_seat_host("lab2x1");
        let data = letibot_bridge::channel::data_dir();
        let _ = std::fs::create_dir_all(&data);
        let _ = std::fs::write(data.join(letibot_room::id::HOST_FILE), "lab2x1\n");
        Coordinator { dir, server }
    }

    fn path(dir: &world::TempDir) -> std::path::PathBuf {
        dir.path().join("room.sock")
    }

    fn socket(&self) -> std::path::PathBuf {
        Self::path(&self.dir)
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.server.stop();
    }
}

/// A peer on `server`'s coordinator, on loopback and announcing nothing: the test dials.
fn peer_on(server: &letibot_room::server::Server, host: &str) -> letibot_room::peer::Peer {
    use letibot_room::peer::{Cookie, Peer, PeerConfig, Tick};
    let (peer, events) = Peer::open(
        PeerConfig::new(host, Cookie::of("a word only this LAN knows"))
            .with_bind(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
            .with_tick(Tick::new(60, 4))
            .without_announce(),
    )
    .expect("a peer on loopback");
    server.with_peer(peer.clone(), events);
    peer
}

/// Another box's coordinator: its seats reach this box's `who` as linked rows.
struct LinkedBox {
    _dir: world::TempDir,
    server: letibot_room::server::Server,
    peer: letibot_room::peer::Peer,
}

impl Drop for LinkedBox {
    fn drop(&mut self) {
        self.server.stop();
        self.peer.stop();
    }
}

fn linked_box(tag: &str, host: &str) -> LinkedBox {
    let dir = world::TempDir::new(tag);
    let server = letibot_room::server::Server::serve(
        &dir.path().join("room.sock"),
        letibot_room::Room::new(),
    )
    .expect("a coordinator on the far box");
    let _ = server.with_seat_host(host);
    let peer = peer_on(&server, host);
    LinkedBox {
        _dir: dir,
        server,
        peer,
    }
}

/// Another seat on the same coordinator: a session's own voice, to write a line the operator
/// reads. The coordinator pushes it to the operator's connection, which is head-api's door.
fn seat(socket: &std::path::Path, name: &str) -> letibot_room::client::Client {
    let wake = Arc::new(|_: &letibot_room::Event| {});
    letibot_room::client::Client::connect_named(
        socket,
        letibot_room::Speaker::top_level(name),
        letibot_room::host_key(),
        wake,
    )
    .expect("a seat on the test coordinator")
}

/// A second operator seat, the way the box's TUI has one. `GET /v1/rooms` counts unread from the
/// `operator` PRINCIPAL's cursor, which every operator seat shares, so this is how a test moves it.
fn operator_seat(socket: &std::path::Path) -> letibot_room::client::Client {
    let wake = Arc::new(|_: &letibot_room::Event| {});
    letibot_room::client::Client::connect_as(
        socket,
        letibot_room::Speaker::top_level("operator"),
        letibot_room::host_key(),
        letibot_room::Seat::Operator,
        wake,
    )
    .expect("a second operator seat on the test coordinator")
}

/// One line said by a session. The host room takes a session's unaddressed line only as an
/// `announce` (`HostRoomUnaddressed`); the operator, which is what the API posts as, is exempt.
fn seat_says(who: &letibot_room::client::Client, room: &str, text: &str) -> u64 {
    let reply = who
        .request(&letibot_room::Request::Say {
            id: "w-1".into(),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: letibot_room::SayKind::Announce,
        })
        .expect("the line lands");
    match reply {
        letibot_room::Response::Said { message, .. } => message.seq,
        other => panic!("the seat was refused: {other:?}"),
    }
}

/// One line said by a session under its own frame id: the room drops a repeated `(author, id)`.
fn seat_says_n(who: &letibot_room::client::Client, room: &str, text: &str, n: usize) -> u64 {
    match who
        .request(&letibot_room::Request::Say {
            id: format!("w-n-{n}"),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: letibot_room::SayKind::Announce,
        })
        .expect("the line lands")
    {
        letibot_room::Response::Said { message, .. } => message.seq,
        other => panic!("the seat was refused: {other:?}"),
    }
}

/// Every JSON body on an events stream, in the order they came.
/// The complete events in what was read: a read can end inside the next event.
fn sse_events(body: &str) -> Vec<Value> {
    let complete = body.rfind("\n\n").map_or("", |end| &body[..end]);
    complete
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

/// Read until a complete event passes `done`, and answer what was read. Other events may come
/// first: the daemon's own sessions move their boards too.
fn read_until_event(s: &mut TcpStream, done: impl Fn(&Value) -> bool) -> String {
    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    while !sse_events(&acc).iter().any(&done) {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
    }
    acc
}

#[test]
fn the_room_routes_list_read_and_say_as_the_operator() {
    let _env = lock_env();
    let world = World::start("rm", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rm");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let seq = seat_says(&writer, "host", "a seat says hello");
    // The writer goes before the list is read: `members` counts the seats connected now, and the
    // one meant to be there is head-api's own operator connection.
    drop(writer);

    let (status, body) = call(addr, "GET", "/v1/rooms", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        v["rooms"],
        json!([{
            "room": "host",
            "members": 1,
            "last_seq": seq,
            "unread": 0,
            "kind": "host",
            "project": "",
            "label": "",
            "last_ts": v["rooms"][0]["last_ts"],
        }]),
        "{body}"
    );
    assert!(
        v["rooms"][0]["last_ts"].as_u64().unwrap_or(0) > 0,
        "the newest line's time: {body}"
    );
    assert!(
        v["rooms"][0].get("unread_since_read").is_none(),
        "no mark, no count: {body}"
    );
    assert_golden(
        "rooms-list.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/host/messages?since=0",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(v["messages"][0]["author"], "s-writer", "{body}");
    assert_eq!(v["messages"][0]["kind"], "session", "{body}");
    assert_eq!(v["messages"][0]["to"], Value::Null, "{body}");
    assert_eq!(v["last_seq"], seq, "{body}");
    assert_golden(
        "rooms-read.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // The chat's own line, said as the operator: the author is the seat, never a body field.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"the chat says hi","kind":"fyi"}"#),
    );
    assert_eq!(status, 201, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["seq"], seq + 1, "{body}");
    assert_golden(
        "rooms-post-201.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    let (_, body) = call(
        addr,
        "GET",
        "/v1/rooms/host/messages?last=1",
        Some(TOKEN_A),
        None,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["messages"][0]["author"], "operator", "{body}");
    assert_eq!(v["messages"][0]["kind"], "operator", "{body}");
    assert_eq!(v["messages"][0]["text"], "the chat says hi", "{body}");
    assert_eq!(
        v["messages"][0]["say"], "fyi",
        "the line's own kind: {body}"
    );

    // The unread count is the room's own, read off the operator principal's cursor - the same one
    // the TUI moves when its room pane reads. A principal that has never read has its cursor at the
    // head, which is why the list above said nothing was unread; one line after a read is one.
    let reader = operator_seat(&room.socket());
    reader
        .request(&letibot_room::Request::Ack { seq: seq + 1 })
        .expect("the seat marks what it has read");
    let later = seat(&room.socket(), "s-later");
    let later_seq = seat_says(&later, "host", "one after the read");
    drop(later);
    drop(reader);
    let (status, body) = call(addr, "GET", "/v1/rooms", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["rooms"][0]["last_seq"], later_seq, "{body}");
    assert_eq!(v["rooms"][0]["unread"], 1, "{body}");
}

#[test]
fn a_room_post_the_room_refuses_keeps_the_rooms_own_code_and_sentence() {
    let _env = lock_env();
    let world = World::start("rmno", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmno");
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    // The size cap is the room's, and its sentence is what a chat shows.
    let long = "x".repeat(letibot_room::MAX_TEXT + 1);
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(&json!({ "text": long }).to_string()),
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "chat_too_long", "{body}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("4000"),
        "the room's own sentence says the cap: {body}"
    );
    assert_golden(
        "rooms-post-400-too-long.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // A `kind` this build has no word for is refused before a frame the room cannot read is sent.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"hi","kind":"shout"}"#),
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "invalid_kind", "{body}");

    // And nothing was said: the room holds no line, refused or not.
    let (_, body) = call(addr, "GET", "/v1/rooms/host/messages", Some(TOKEN_A), None);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 0, "{body}");
}

#[test]
fn an_unknown_room_is_404_and_a_room_that_is_not_there_is_503() {
    let _env = lock_env();
    let world = World::start("rm404", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rm404");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/nowhere/messages",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "unknown_chat_room", "{body}");
    assert_golden(
        "rooms-read-404.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // No coordinator at the socket at all: the chat is told the room is not reachable, in words
    // that name the socket, and never an empty list it could mistake for a quiet box.
    let missing = world.dir.path().join("no-room.sock");
    let dark = start_server_full(&world, None, None, Some(missing));
    for path in ["/v1/rooms", "/v1/rooms/host/messages", "/v1/rooms/events"] {
        let (status, body) = call(dark, "GET", path, Some(TOKEN_A), None);
        assert_eq!(status, 503, "{path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "room_unreachable", "{path}: {body}");
    }
    let (status, body) = call(
        dark,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"hi"}"#),
    );
    assert_eq!(status, 503, "{body}");
}

#[test]
fn the_events_stream_delivers_what_the_rooms_say() {
    let _env = lock_env();
    let world = World::start("rmsse", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmsse");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");

    let mut stream = request(addr, "GET", "/v1/rooms/events", Some(TOKEN_A), None);
    let head = read_until(&mut stream, "\r\n\r\n");
    assert!(head.contains("text/event-stream"), "{head}");

    seat_says(&writer, "host", "a seat says hello");
    // A frame is complete at its blank line, which can arrive in a later read than its row.
    let seen = read_until_event(&mut stream, |e| e["text"] == "a seat says hello");
    assert!(seen.contains("event: message"), "{seen}");
    let theirs = sse_events(&seen);
    assert_eq!(
        theirs.last().map(|e| e["room"].clone()),
        Some(json!("host")),
        "{seen}"
    );
    assert_eq!(
        theirs.last().map(|e| e["say"].clone()),
        Some(json!("announce")),
        "{seen}"
    );

    // The operator's own line reaches the stream too: the room never pushes an author their own
    // words back, and every stream here IS the operator.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"the chat says hi"}"#),
    );
    assert_eq!(status, 201, "{body}");
    let seen = read_until_event(&mut stream, |e| e["text"] == "the chat says hi");

    let events = sse_events(&seen);
    assert_eq!(events.len(), 1, "{seen}");
    assert_eq!(events[0]["author"], "operator", "{seen}");
    assert_eq!(events[0]["text"], "the chat says hi", "{seen}");
    assert!(
        events[0]["seq"].is_number(),
        "an event is one message row: {seen}"
    );
    // The row names its room and its kind, so an open room appends it rather than refetching.
    assert_eq!(events[0]["room"], "host", "{seen}");
    assert_eq!(events[0]["say"], "post", "{seen}");
}

#[test]
fn a_rooms_read_mark_counts_what_others_said_after_it_and_caps_at_a_hundred() {
    let _env = lock_env();
    let world = World::start("rmmark", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmmark");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let mark = seat_says_n(&writer, "host", "read up to here", 0);
    seat_says_n(&writer, "host", "one", 1);
    seat_says_n(&writer, "host", "two", 2);
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"the operator's own line is not unread"}"#),
    );
    assert_eq!(status, 201, "{body}");

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/rooms?read=host:{mark}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["rooms"][0]["unread_since_read"], 2, "{body}");

    // A mark that does not parse is skipped, never a refused list.
    let (status, body) = call(addr, "GET", "/v1/rooms?read=host:x,:3", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["rooms"][0].get("unread_since_read").is_none(), "{body}");

    // A seat's post budget is 10 a window, so the hundred lines come from a dozen seats.
    let others: Vec<_> = (0..12)
        .map(|i| seat(&room.socket(), &format!("s-many-{i}")))
        .collect();
    for n in 0..108 {
        seat_says_n(&others[n / 9], "host", &format!("line {n}"), n);
    }
    let (_, body) = call(addr, "GET", "/v1/rooms?read=host%3A0", Some(TOKEN_A), None);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["rooms"][0]["unread_since_read"], 100, "{body}");
}

#[test]
fn who_lists_the_live_seats_with_their_box() {
    let _env = lock_env();
    let world = World::start("rmwho", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmwho");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let seat_a = seat(&room.socket(), "s-alex");

    let (status, body) = call(addr, "GET", "/v1/rooms/who", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["you"].is_string(), "{body}");
    let seats = v["seats"].as_array().expect("seats");
    let alex = seats
        .iter()
        .find(|s| s["id"] == "s-alex")
        .unwrap_or_else(|| panic!("the live seat is listed: {body}"));
    for key in [
        "name", "seat_id", "kind", "project", "label", "doing", "box",
    ] {
        assert!(alex.get(key).is_some(), "{key}: {body}");
    }
    assert_eq!(alex["connected"], true, "{body}");
    assert!(
        alex["name"].as_str().unwrap_or("").starts_with("s-alex"),
        "{body}"
    );
    drop(seat_a);

    let (status, _) = call(addr, "POST", "/v1/rooms/who", Some(TOKEN_A), Some("{}"));
    assert_eq!(status, 405);
    let (status, body) = call(addr, "GET", "/v1/rooms/who", Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
}

/// `GET /v1/rooms/who` carries the verdicts a listing folds by - `infra`, `gone`, `package` and
/// `children_count` on every row, plus `parent` where this box's store names one - and `?all=1`
/// answers the rows the default list left out, so a chat with its own fold and its own "show all"
/// has something to show and never has to guess an age or a parent from an id.
#[test]
fn the_who_rows_carry_the_fold_keys_and_all_answers_the_folded_ones() {
    let _env = lock_env();
    let world = World::start("rmwhofold", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmwhofold");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let session_seat = letibot_room::SeatId::of_session("lab2x1", &world.session).to_string();
    let _sess = seated(
        &room.socket(),
        &world.session,
        letibot_room::Seat::Session,
        &session_seat,
        "sess",
    );
    // The room's own machinery: one of the agents the coordinator dials in for a tag. Nobody
    // started it and nobody chats with it.
    const INFRA_SEAT: &str = "lab2x1/s-room-lab2x1-hermetic";
    let _infra = seated(
        &room.socket(),
        "s-room-lab2x1-hermetic",
        letibot_room::Seat::Session,
        INFRA_SEAT,
        "hermetic",
    );
    // The tree this box's store holds: the live session started one package.
    stored_subagent(&world, &world.session, "s-package", "hermetic-test-git");

    let (status, body) = call(addr, "GET", "/v1/rooms/who", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let seats = v["seats"].as_array().expect("seats");
    for row in seats {
        for key in ["infra", "gone", "package", "children_count"] {
            assert!(row.get(key).is_some(), "{key}: {body}");
        }
        assert_ne!(row["infra"], json!(true), "the default list folds: {body}");
    }
    let sess = seats
        .iter()
        .find(|s| s["seat_id"] == json!(session_seat))
        .unwrap_or_else(|| panic!("the live seat is listed: {body}"));
    assert_eq!(sess["infra"], false, "{body}");
    assert_eq!(sess["gone"], false, "{body}");
    assert_eq!(sess["package"], false, "{body}");
    // The one child this store holds is the badge a listing folds the packages under.
    assert_eq!(sess["children_count"], 1, "{body}");

    let (status, body) = call(addr, "GET", "/v1/rooms/who?all=1", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let shown = v["seats"].as_array().expect("seats");
    let infra = shown
        .iter()
        .find(|s| s["seat_id"] == json!(INFRA_SEAT))
        .unwrap_or_else(|| panic!("`all` answers the room's own seat: {body}"));
    assert_eq!(infra["infra"], true, "{body}");
    assert_eq!(infra["gone"], false, "{body}");
    assert_eq!(infra["children_count"], 0, "{body}");
    // `all` adds rows and removes none.
    assert!(shown.len() > seats.len(), "{body}");
}

#[test]
fn a_dm_said_through_the_api_reaches_the_seat_and_reads_back() {
    let _env = lock_env();
    let world = World::start("rmdm", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmdm");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let sam = seat(&room.socket(), "s-sam");

    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/dm/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"a word for sam","to":"s-sam"}"#),
    );
    assert_eq!(status, 201, "{body}");

    let read = sam
        .request(&letibot_room::Request::Read {
            room: "dm".into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        })
        .expect("the seat reads its dms");
    match read {
        letibot_room::Response::History(h) => assert!(
            h.rows
                .iter()
                .any(|m| m.text == "a word for sam" && m.author == "operator"),
            "{h:?}"
        ),
        other => panic!("the seat's dm read: {other:?}"),
    }

    let (status, body) = call(addr, "GET", "/v1/rooms/dm/messages", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let line = v["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["text"] == "a word for sam")
        .unwrap_or_else(|| panic!("the operator reads its own dm back: {body}"));
    // The room resolves `to` to the printed handle, `name@box`.
    assert!(
        line["to"].as_str().unwrap_or("").starts_with("s-sam@"),
        "{body}"
    );
}

/// A thread reply in a dm goes through with or without `to` - the room reads the party off the
/// root - and the seat it is for hears it on the thread. A plain dm with neither has no party
/// anywhere, and is refused here by name rather than with the room's sentence about rooms.
#[test]
fn a_dm_thread_reply_needs_no_to_and_a_plain_dm_is_refused_by_name() {
    let _env = lock_env();
    let world = World::start("rmdmthread", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmdmthread");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let sam = seat(&room.socket(), "s-sam");

    // Sam opens the dm: the thread's root.
    let root = match sam
        .request(&letibot_room::Request::Dm {
            id: "w-1".into(),
            to: "operator".into(),
            text: "which port?".into(),
            thread: None,
            attachments: Vec::new(),
        })
        .expect("the dm lands")
    {
        letibot_room::Response::Said { message, .. } => message.seq,
        other => panic!("the seat was refused: {other:?}"),
    };

    // Without `to`: the shape a pane sends once it has lost the peer.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/dm/messages",
        Some(TOKEN_A),
        Some(&json!({ "text": "5433", "thread": root }).to_string()),
    );
    assert_eq!(status, 201, "{body}");
    // With `to` naming the same party: the same reply.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/dm/messages",
        Some(TOKEN_A),
        Some(&json!({ "text": "and only that one", "thread": root, "to": "s-sam" }).to_string()),
    );
    assert_eq!(status, 201, "{body}");
    let last: u64 = serde_json::from_str::<Value>(&body).unwrap()["seq"]
        .as_u64()
        .unwrap();

    // Sam reads the thread and finds both, each said to it - the first without the body having
    // named it.
    match sam
        .request(&letibot_room::Request::Read {
            room: "dm".into(),
            since: 0,
            last: None,
            thread: Some(root),
            before: None,
        })
        .expect("the seat reads its thread")
    {
        letibot_room::Response::History(h) => {
            let texts: Vec<&str> = h.rows.iter().map(|m| m.text.as_str()).collect();
            assert_eq!(texts, ["which port?", "5433", "and only that one"], "{h:?}");
            assert!(
                h.rows
                    .iter()
                    .skip(1)
                    .all(|m| m.to.as_deref().is_some_and(|t| t.starts_with("s-sam"))),
                "{h:?}"
            );
        }
        other => panic!("the seat's thread read: {other:?}"),
    }

    // A plain dm - no `to`, no thread - has no party anywhere. Refused by name, not with the
    // room's sentence about rooms, and nothing was said.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/dm/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"hello?"}"#),
    );
    assert_eq!(status, 400, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "dm_needs_to", "{body}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("`to`"),
        "{body}"
    );
    assert!(!body.contains("not a room you can see"), "{body}");
    // A `thread` that is not a whole number is that refusal, never a silently dropped thread that
    // would read as the plain dm above.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/dm/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"hello?","thread":-1}"#),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("invalid_request"), "{body}");

    // Nothing past the two replies reached Sam.
    match sam
        .request(&letibot_room::Request::Read {
            room: "dm".into(),
            since: last,
            last: None,
            thread: None,
            before: None,
        })
        .expect("the seat reads its dms")
    {
        letibot_room::Response::History(h) => assert!(h.rows.is_empty(), "{h:?}"),
        other => panic!("the seat's dm read: {other:?}"),
    }
}

#[test]
fn the_room_routes_are_owner_only() {
    let _env = lock_env();
    let world = World::start("rmown", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmown");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let blob_path = format!("/v1/rooms/blobs/{}", "a".repeat(64));
    for (method, path, body) in [
        ("GET", "/v1/rooms", None),
        ("GET", "/v1/rooms/host/messages", None),
        ("POST", "/v1/rooms/host/messages", Some(r#"{"text":"hi"}"#)),
        ("GET", "/v1/rooms/events", None),
        ("GET", "/v1/rooms/who", None),
        ("GET", "/v1/rooms/read", None),
        ("POST", "/v1/rooms/blobs", Some("x")),
        ("GET", blob_path.as_str(), None),
    ] {
        let (status, body) = call(addr, method, path, Some(TOKEN_B), body);
        assert_eq!(status, 403, "{method} {path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "not_owner", "{method} {path}: {body}");
    }
}

/// One line said under a root, so a ref to it has a thread to answer with.
fn seat_replies(who: &letibot_room::client::Client, room: &str, text: &str, root: u64) -> u64 {
    match who
        .request(&letibot_room::Request::Say {
            id: format!("t-{root}"),
            room: room.into(),
            text: text.into(),
            to: None,
            thread: Some(root),
            refs: Vec::new(),
            attachments: Vec::new(),
            kind: letibot_room::SayKind::Announce,
        })
        .expect("the reply lands")
    {
        letibot_room::Response::Said { message, .. } => message.seq,
        other => panic!("the seat was refused: {other:?}"),
    }
}

/// A reader holding `#<seq>` and nothing else: the door answers the line, the room it was said in,
/// the root it hangs from and the thread it hangs in. The room is in the answer rather than the
/// request because the box counts every room with one counter, which is the whole reason a writer of
/// a ref never had to name one.
#[test]
fn a_room_ref_resolves_a_seq_to_its_room_its_anchor_and_its_thread() {
    let _env = lock_env();
    let world = World::start("rmref", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmref");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let root = seat_says(&writer, "host", "the plan for the migration");
    let line = seat_replies(&writer, "host", "the first step is done", root);
    drop(writer);

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/rooms/ref?ref=%23{line}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["ref"], format!("#{line}"), "{body}");
    assert_eq!(
        v["host"], "lab2x1",
        "the answer says which box answered: {body}"
    );
    assert_eq!(v["seq"], line, "{body}");
    assert_eq!(v["room"], "host", "the room comes back: {body}");
    assert_eq!(v["author"], "s-writer", "{body}");
    assert_eq!(v["text"], "the first step is done", "{body}");
    assert_eq!(v["root"], root, "the line hangs from its root: {body}");
    assert_eq!(v["url"], format!("/room/host?msg={line}"), "{body}");
    let thread: Vec<Value> = v["thread"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["seq"].clone())
        .collect();
    assert_eq!(
        thread,
        vec![json!(root), json!(line)],
        "oldest first: {body}"
    );
}

/// The door answers a dm line its reader is not one end of. The person's own page carries refs to
/// pair lines they were not a party to, and `Dms` already reads every pair on this box: a ref that
/// broke there would be a dead link on the one screen allowed to follow it. That the frame marks
/// nothing of the room's is its own rule, tested in the room where it lives.
#[test]
fn the_door_resolves_a_dm_line_its_reader_is_not_one_end_of() {
    let _env = lock_env();
    let world = World::start("rmrefdm", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmrefdm");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let other = seat(&room.socket(), "s-other");
    let seq = match writer
        .request(&letibot_room::Request::Dm {
            id: "d-1".into(),
            to: "s-other".into(),
            text: "the gate is red, and here is why".into(),
            thread: None,
            attachments: Vec::new(),
        })
        .expect("the dm lands")
    {
        letibot_room::Response::Said { message, .. } => message.seq,
        other => panic!("the dm was refused: {other:?}"),
    };
    drop(other);
    drop(writer);

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/rooms/ref?ref=%23{seq}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["room"], "dm", "the number alone answers the dm: {body}");
    assert_eq!(v["text"], "the gate is red, and here is why", "{body}");
    assert!(
        v["author"]
            .as_str()
            .is_some_and(|a| a.starts_with("s-writer")),
        "{body}"
    );
    assert!(
        v["to"].as_str().is_some_and(|t| t.starts_with("s-other")),
        "{body}"
    );
}

/// A chip cannot show a record, and a client should not have to cut one: the answer carries the
/// first line short, and the whole of it beside it.
#[test]
fn a_resolved_ref_cuts_the_excerpt_and_keeps_the_whole_line() {
    let _env = lock_env();
    let world = World::start("rmrefcut", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmrefcut");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let long = "x".repeat(200);
    let line = seat_says(&writer, "host", &long);
    drop(writer);

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/rooms/ref?ref=%23{line}"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["text"], long, "the whole line is still the line: {body}");
    let excerpt = v["excerpt"].as_str().unwrap();
    assert_eq!(excerpt.chars().count(), 161, "{excerpt}");
    assert!(excerpt.ends_with('…'), "{excerpt}");
    assert!(excerpt.starts_with("xxxx"), "{excerpt}");
}

/// A number this box never issued is nowhere - not in one room and everywhere in the others, because
/// the counter is the box's, not the room's.
#[test]
fn a_room_ref_the_box_never_issued_is_404() {
    let _env = lock_env();
    let world = World::start("rmrefno", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmrefno");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    seat_says(&writer, "host", "one line, and no other");
    drop(writer);

    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/ref?ref=%239999",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "unknown_ref", "{body}");
}

/// A ref may name another box. This one answers for its own log and refuses the other by name, with
/// the door to ask at, because the peer link between boxes carries messages and not reads - so a
/// ref is not a thing this box may quietly forward.
#[test]
fn a_room_ref_naming_another_box_names_the_door_to_ask() {
    let _env = lock_env();
    let world = World::start("rmrefbox", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmrefbox");
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/ref?ref=lab1x1%2312171",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "ref_other_box", "{body}");
    let why = v["error"]["message"].as_str().unwrap();
    assert!(why.contains("lab1x1"), "it says which box: {why}");
    assert!(why.contains("/v1/rooms/ref"), "and where to ask it: {why}");
}

/// A `ref` that is not a reference is refused at the door, before a frame is sent: `#` alone, a word
/// after the `#`, and zero - which the room's counter never issues - are all the same mistake.
#[test]
fn a_room_ref_that_is_not_a_reference_is_400() {
    let _env = lock_env();
    let world = World::start("rmrefbad", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmrefbad");
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    for query in [
        "",
        "ref=",
        "ref=%23",
        "ref=%23abc",
        "ref=%230",
        "ref=nonsense",
    ] {
        let path = if query.is_empty() {
            "/v1/rooms/ref".to_string()
        } else {
            format!("/v1/rooms/ref?{query}")
        };
        let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
        assert_eq!(status, 400, "{path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "invalid_ref", "{path}: {body}");
    }
}

/// Every room route is the owner's, and this one more so than most: it reads any line on the box,
/// including a dm line neither end of it is party to, because the person's own page carries refs to
/// those. A token that is not the owner's gets the door's answer, not a hint about the number.
#[test]
fn a_room_ref_a_non_owner_token_cannot_read() {
    let _env = lock_env();
    let world = World::start("rmrefown", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmrefown");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let line = seat_says(&writer, "host", "a line only the owner may resolve");
    drop(writer);

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/rooms/ref?ref=%23{line}"),
        Some(TOKEN_B),
        None,
    );
    assert_eq!(status, 403, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "not_owner", "{body}");
}

/// A picture goes into the coordinator's blob store, a line names it, the line reads back with its
/// attachment and a `blob:` ref in its words, and the bytes come back by id with an immutable
/// cache. A file that is not a picture and an id that is not a blob are refused before the room.
#[test]
fn a_room_line_carries_a_picture_the_chat_uploaded() {
    let _env = lock_env();
    let world = World::start("rmblob", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmblob");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let png = letibot_transcript::testing::png(8, 8);

    let (status, _, body) = raw_call(
        addr,
        "POST",
        "/v1/rooms/blobs",
        TOKEN_A,
        &[("X-Filename", "shot%20one.png")],
        &png,
    );
    let body = String::from_utf8_lossy(&body).to_string();
    assert_eq!(status, 201, "{body}");
    let a: Value = serde_json::from_str(&body).unwrap();
    let id = a["id"].as_str().unwrap().to_string();
    assert_eq!(id.len(), 64, "{body}");
    assert_eq!(a["mime"], "image/png", "{body}");
    assert_eq!(a["name"], "shot one.png", "{body}");
    assert_eq!(a["bytes"], png.len(), "{body}");

    let (status, _, body) = raw_call(
        addr,
        "POST",
        "/v1/rooms/blobs",
        TOKEN_A,
        &[],
        b"just some words",
    );
    assert_eq!(status, 415, "{}", String::from_utf8_lossy(&body));

    // Text named `.txt` is a file the room carries; binary bytes under that name are not.
    let page = "URL: https://example.org/\n\nSome words, \u{e9}t\u{e9}.\n".as_bytes();
    let (status, _, body) = raw_call(
        addr,
        "POST",
        "/v1/rooms/blobs",
        TOKEN_A,
        &[("X-Filename", "page.txt")],
        page,
    );
    let body = String::from_utf8_lossy(&body).to_string();
    assert_eq!(status, 201, "{body}");
    let t: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(t["mime"], "text/plain", "{body}");
    assert_eq!(t["name"], "page.txt", "{body}");
    for bytes in [&b"bad \xff\xfe utf-8"[..], &b"nul\0inside"[..]] {
        let (status, _, body) = raw_call(
            addr,
            "POST",
            "/v1/rooms/blobs",
            TOKEN_A,
            &[("X-Filename", "page.txt")],
            bytes,
        );
        assert_eq!(status, 415, "{}", String::from_utf8_lossy(&body));
    }

    let said = json!({ "text": "look", "attachments": [{ "id": id, "name": "shot]one" }] });
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(&said.to_string()),
    );
    assert_eq!(status, 201, "{body}");
    // A picture alone is a line: the words are the reference.
    let alone = json!({ "attachments": [id] });
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(&alone.to_string()),
    );
    assert_eq!(status, 201, "{body}");

    let (_, body) = call(
        addr,
        "GET",
        "/v1/rooms/host/messages?last=2",
        Some(TOKEN_A),
        None,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    let first = &v["messages"][0];
    assert_eq!(first["attachments"][0]["id"], id.as_str(), "{body}");
    assert_eq!(first["attachments"][0]["mime"], "image/png", "{body}");
    assert_eq!(
        first["text"],
        format!("look\n![shotone](blob:{id})"),
        "{body}"
    );
    assert_eq!(
        v["messages"][1]["text"],
        format!("![picture](blob:{id})"),
        "{body}"
    );

    let path = format!("/v1/rooms/blobs/{id}");
    let (status, head, bytes) = raw_call(addr, "GET", &path, TOKEN_A, &[], b"");
    assert_eq!(status, 200, "{head}");
    assert_eq!(bytes, png);
    assert!(head.contains("content-type: image/png"), "{head}");
    assert!(head.contains("immutable"), "{head}");
    let tag = format!("\"{id}\"");
    let (status, _, bytes) = raw_call(
        addr,
        "GET",
        &path,
        TOKEN_A,
        &[("If-None-Match", tag.as_str())],
        b"",
    );
    assert_eq!(status, 304);
    assert!(bytes.is_empty());

    let missing = format!("/v1/rooms/blobs/{}", "0".repeat(64));
    let (status, _, body) = raw_call(addr, "GET", &missing, TOKEN_A, &[], b"");
    assert_eq!(status, 404, "{}", String::from_utf8_lossy(&body));

    for bad in [
        json!({ "text": "x", "attachments": ["nope"] }),
        json!({ "text": "x", "attachments": [id, id, id, id, id] }),
        json!({ "text": "x", "attachments": "nope" }),
        json!({ "attachments": [] }),
    ] {
        let (status, body) = call(
            addr,
            "POST",
            "/v1/rooms/host/messages",
            Some(TOKEN_A),
            Some(&bad.to_string()),
        );
        assert_eq!(status, 400, "{bad}: {body}");
    }
    // An id the store does not hold is the room's own refusal.
    let unknown = json!({ "text": "x", "attachments": ["1".repeat(64)] });
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(&unknown.to_string()),
    );
    assert_eq!(status, 404, "{body}");
}

// ──────────────────────── the seats routes, for a chat ────────────────────────

/// One seated connection on the test coordinator: the stable seat id and the label it is drawn by.
fn seated(
    socket: &std::path::Path,
    session: &str,
    seat: letibot_room::Seat,
    id: &str,
    nick: &str,
) -> letibot_room::client::Client {
    let wake = Arc::new(|_: &letibot_room::Event| {});
    letibot_room::client::Client::connect_seated(
        socket,
        letibot_room::Speaker::top_level(session),
        letibot_room::host_key(),
        seat,
        id,
        nick,
        wake,
    )
    .expect("a seated client on the test coordinator")
}

/// A child session the store holds, as a subagent row: its parent is named.
fn stored_subagent(world: &World, parent: &str, id: &str, title: &str) {
    Store::open(&world.store_path)
        .expect("the store")
        .put_session(&SessionRecord {
            id: id.into(),
            title: Some(title.into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: Some(parent.into()),
        })
        .expect("a stored subagent");
}

/// `GET /v1/seats` lists every seat the coordinator knows, with its printed handle, kind,
/// box, liveness, who line, open board rows and last activity; subagents only with `?all=1`.
#[test]
fn the_seats_list_shows_the_rooms_seats_and_their_open_rows() {
    let _env = lock_env();
    let world = World::start("seats", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("seats");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let session_seat = letibot_room::SeatId::of_session("lab2x1", &world.session).to_string();
    const CC_SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let _session = seated(
        &room.socket(),
        &world.session,
        letibot_room::Seat::Session,
        &session_seat,
        "sess",
    );
    let _cc = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        CC_SEAT,
        "cc-seat",
    );
    put_board(
        &world,
        &[
            board_row("ship the seats list", TodoStatus::InProgress, TodoBy::Model),
            board_row("write the fixture", TodoStatus::Completed, TodoBy::Model),
        ],
    );
    Store::open(&world.store_path)
        .expect("the store")
        .put_seat_todos(
            CC_SEAT,
            &[board_row(
                "review the routes",
                TodoStatus::Pending,
                TodoBy::Operator,
            )],
        )
        .expect("the seat's board");
    stored_subagent(&world, &world.session, "s-head-seats-kid", "a child");
    Store::open(&world.store_path)
        .expect("the store")
        .put_todos(
            "s-head-seats-kid",
            &[board_row(
                "the child's row",
                TodoStatus::Pending,
                TodoBy::Model,
            )],
        )
        .expect("the child's board");

    let (status, body) = call(addr, "GET", "/v1/seats", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let seats = v["seats"].as_array().expect("seats");
    assert_eq!(seats.len(), 2, "the operator is no seat: {body}");
    let sess = seats
        .iter()
        .find(|s| s["kind"] == "session")
        .expect("the session seat");
    assert_eq!(sess["id"], session_seat, "{body}");
    assert_eq!(sess["name"], "sess@lab2x1", "{body}");
    assert_eq!(sess["box"], "lab2x1", "{body}");
    assert_eq!(sess["live"], true, "{body}");
    assert_eq!(
        sess["open_rows"].as_array().expect("open rows").len(),
        1,
        "only the unfinished row: {body}"
    );
    assert_eq!(sess["open_rows"][0]["content"], "ship the seats list");
    assert_eq!(sess["open_rows"][0]["status"], "in_progress");
    assert!(sess["who"].as_str().unwrap_or("").contains("sess@lab2x1"));
    assert!(
        sess.get("last_activity_ms").is_some(),
        "the key is always drawn: {body}"
    );
    let cc = seats
        .iter()
        .find(|s| s["kind"] == "cc-seat")
        .expect("the cc seat");
    assert_eq!(cc["id"], CC_SEAT, "{body}");
    assert_eq!(cc["name"], "cc@lab2x1", "{body}");
    assert_eq!(cc["open_rows"][0]["content"], "review the routes", "{body}");
    assert_eq!(cc["open_rows"][0]["by"], "operator", "{body}");
    assert_eq!(cc["last_activity_ms"], Value::Null, "{body}");
    assert_golden(
        "seats-list.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // `?all=1` adds the subagent session the coordinator's `who` never lists.
    let (status, body) = call(addr, "GET", "/v1/seats?all=1", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let seats = v["seats"].as_array().expect("seats");
    assert_eq!(seats.len(), 3, "the child is a seat only with all: {body}");
    let kid = seats
        .iter()
        .find(|s| s["subagent"] == true)
        .expect("the child");
    assert_eq!(kid["id"], "lab2x1/s-head-seats-kid", "{body}");
    assert_eq!(kid["kind"], "session", "{body}");
    assert_eq!(kid["live"], false, "{body}");
    assert_eq!(kid["open_rows"][0]["content"], "the child's row", "{body}");
    assert!(
        kid["who"].as_str().unwrap_or("").contains("child of"),
        "{body}"
    );
}

/// A seat's board is the MCP `todos` tool's own board (`?all=1` includes finished rows),
/// and a seat's messages are the operator's DM thread in both directions.
#[test]
fn a_seats_board_and_dm_thread_are_the_tools_and_the_operators_own() {
    let _env = lock_env();
    let world = World::start("seatmsg", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("seatmsg");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let heard: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let client = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    let inbox = heard.clone();
    client.on_chat(Arc::new(move |m, _| {
        inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(m.text.clone());
    }));
    Store::open(&world.store_path)
        .expect("the store")
        .put_seat_todos(
            SEAT,
            &[
                board_row("review the routes", TodoStatus::InProgress, TodoBy::Model),
                board_row("write the doc", TodoStatus::Completed, TodoBy::Operator),
            ],
        )
        .expect("the seat's board");

    // Default: the rows that are work, exactly as `todos` shows them.
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/seats/{SEAT}/todos"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["seat"], SEAT, "{body}");
    let rows = v["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 1, "the finished row is history: {body}");
    assert_eq!(rows[0]["content"], "review the routes");
    assert_eq!(rows[0]["status"], "in_progress");
    assert_eq!(rows[0]["by"], "model");
    assert!(rows[0].get("needs").is_some(), "the waits travel: {body}");
    assert_golden(
        "seats-todos.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/seats/{SEAT}/todos?all=1"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["rows"].as_array().expect("rows").len(), 2, "{body}");

    // A DM from the chat lands on the seat's channel as the operator's words.
    let (status, body) = call(
        addr,
        "POST",
        &format!("/v1/seats/{SEAT}/messages"),
        Some(TOKEN_A),
        Some(r#"{"text":"the gate is green"}"#),
    );
    assert_eq!(status, 201, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert!(v["seq"].is_number(), "{body}");
    wait_until("the seat's channel to hear the dm", || {
        heard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|t| t == "the gate is green")
    });
    // A DM the seat says back is in the same thread, and the thread is only this seat's.
    let sent = client
        .request(&letibot_room::Request::Dm {
            id: "seat-dm-1".into(),
            to: "operator".into(),
            text: "the board is clear".into(),
            thread: None,
            attachments: Vec::new(),
        })
        .expect("a dm to the operator");
    assert!(
        matches!(sent, letibot_room::Response::Said { .. }),
        "{sent:?}"
    );
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/seats/{SEAT}/messages?since=0"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let messages = v["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 2, "the thread is two lines: {body}");
    assert_eq!(messages[0]["text"], "the gate is green", "{body}");
    assert_eq!(messages[1]["text"], "the board is clear", "{body}");
    assert_golden(
        "seats-messages.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );
}

/// `GET /v1/seats/events` carries the operator's DMs as `message` and a board that moved as
/// `board`.
#[test]
fn the_seats_events_stream_carries_a_dm_and_a_board_change() {
    let _env = lock_env();
    let world = World::start("seatse", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("seatse");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let client = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    Store::open(&world.store_path)
        .expect("the store")
        .put_seat_todos(
            SEAT,
            &[board_row("first row", TodoStatus::Pending, TodoBy::Model)],
        )
        .expect("the seat's board");

    let mut stream = request(addr, "GET", "/v1/seats/events", Some(TOKEN_A), None);
    let head = read_until(&mut stream, "\r\n\r\n");
    assert!(head.contains("text/event-stream"), "{head}");

    // A DM the chat says is fanned to the stream (the room never pushes an author their own words).
    let (status, body) = call(
        addr,
        "POST",
        &format!("/v1/seats/{SEAT}/messages"),
        Some(TOKEN_A),
        Some(r#"{"text":"a line from the chat"}"#),
    );
    assert_eq!(status, 201, "{body}");
    let seen = read_until_event(&mut stream, |e| e["text"] == "a line from the chat");
    assert!(seen.contains("event: message"), "{seen}");
    let events = sse_events(&seen);
    let dm = events
        .iter()
        .find(|e| e["text"] == "a line from the chat")
        .unwrap_or_else(|| panic!("the chat's line rides the stream: {seen}"));
    assert_eq!(dm["room"], "dm", "{seen}");

    // A board that moved is read from the store and said as its open rows.
    Store::open(&world.store_path)
        .expect("the store")
        .put_seat_todos(
            SEAT,
            &[
                board_row("first row", TodoStatus::Completed, TodoBy::Model),
                board_row("second row", TodoStatus::InProgress, TodoBy::Model),
            ],
        )
        .expect("the seat's board moved");
    let seen = read_until_event(&mut stream, |e| e["seat"] == SEAT);
    assert!(seen.contains("event: board"), "{seen}");
    let events = sse_events(&seen);
    let board = events
        .iter()
        .find(|e| e["seat"] == SEAT)
        .unwrap_or_else(|| panic!("the board event names the seat: {seen}"));
    assert_eq!(board["rows"].as_array().expect("rows").len(), 1, "{seen}");
    assert_eq!(board["rows"][0]["content"], "second row", "{seen}");

    // A DM the seat says reaches the operator's connection and rides the stream.
    let sent = client
        .request(&letibot_room::Request::Dm {
            id: "seat-dm-e1".into(),
            to: "operator".into(),
            text: "a line from the seat".into(),
            thread: None,
            attachments: Vec::new(),
        })
        .expect("a dm to the operator");
    assert!(
        matches!(sent, letibot_room::Response::Said { .. }),
        "{sent:?}"
    );
    let seen = read_until_event(&mut stream, |e| e["text"] == "a line from the seat");
    assert!(seen.contains("event: message"), "{seen}");
}

/// A dm the room files as a record reaches a head's live streams WHOLE. The pointer
/// (`It is. The stills come from … [record #8125, 618 bytes: room read #8125]`) is for a model's
/// wake; the operator's letichat drew it until the view reloaded from history.
#[test]
fn a_618_byte_dm_reaches_the_live_streams_whole() {
    let _env = lock_env();
    let world = World::start("seatrec", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("seatrec");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let peer = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );

    // Both live doors of a head: the operator's DMs, and every room's lines.
    let mut seats = request(addr, "GET", "/v1/seats/events", Some(TOKEN_A), None);
    let head = read_until(&mut seats, "\r\n\r\n");
    assert!(head.contains("text/event-stream"), "{head}");
    let mut rooms = request(addr, "GET", "/v1/rooms/events", Some(TOKEN_A), None);
    let head = read_until(&mut rooms, "\r\n\r\n");
    assert!(head.contains("text/event-stream"), "{head}");

    const FIRST: &str = "It is. The stills come from the run's own frames.";
    let whole = format!("{FIRST} {}", "x".repeat(618 - FIRST.len() - 1));
    assert_eq!(whole.len(), 618, "the operator's own byte count");
    let sent = peer
        .request(&letibot_room::Request::Dm {
            id: "seat-dm-record".into(),
            to: "operator".into(),
            text: whole.clone(),
            thread: None,
            attachments: Vec::new(),
        })
        .expect("a dm to the operator");
    let letibot_room::Response::Said { message, .. } = sent else {
        panic!("{sent:?}")
    };
    assert_eq!(
        message.text,
        letibot_room::chat::record_line(message.seq, &whole),
        "the room filed the dm as a record"
    );

    for (stream, door) in [(&mut seats, "seats"), (&mut rooms, "rooms")] {
        let seen = read_until_event(stream, |e| e["seq"] == json!(message.seq));
        let row = sse_events(&seen)
            .into_iter()
            .find(|e| e["seq"] == json!(message.seq))
            .unwrap_or_else(|| panic!("the dm rides the {door} stream: {seen}"));
        assert_eq!(row["text"], json!(whole), "the {door} stream: {seen}");
        assert!(
            !seen.contains("[record #"),
            "a person is never shown the pointer ({door}): {seen}"
        );
    }

    // And a reload reads the same text: the live row and history are one message.
    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/dm/messages?last=1",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["messages"][0]["text"], json!(whole), "{body}");
}

/// A dm conversation pages back: `before` reads the newest `last` lines under a seq, so a chat
/// can show a dm longer than one window instead of asking for a wider one than the room hands out.
#[test]
fn a_dm_pages_back_with_before() {
    let _env = lock_env();
    let world = World::start("dmbefore", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("dmbefore");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-5b1d0e2a-7c4f-4e19-8a3b-0123456789cd";
    let peer = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "pager",
    );
    let mut seqs = Vec::new();
    for n in 0..6 {
        let sent = peer
            .request(&letibot_room::Request::Dm {
                id: format!("dm-before-{n}"),
                to: "operator".into(),
                text: format!("line {n}"),
                thread: None,
                attachments: Vec::new(),
            })
            .expect("a dm to the operator");
        let letibot_room::Response::Said { message, .. } = sent else {
            panic!("{sent:?}")
        };
        seqs.push(message.seq);
    }
    let read = |path: &str| {
        let (status, body) = call(addr, "GET", path, Some(TOKEN_A), None);
        assert_eq!(status, 200, "{path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        let got: Vec<u64> = v["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["seq"].as_u64().unwrap())
            .collect();
        (got, v["last_seq"].clone())
    };

    let (window, last_seq) = read("/v1/rooms/dm/messages?last=3");
    assert_eq!(window, seqs[3..], "the newest window");
    assert_eq!(last_seq, json!(seqs[5]));
    let (page, last_seq) = read(&format!("/v1/rooms/dm/messages?last=3&before={}", seqs[3]));
    assert_eq!(page, seqs[..3], "one page under the window");
    assert_eq!(
        last_seq,
        json!(seqs[5]),
        "last_seq is still the room's newest"
    );
    let (top, _) = read(&format!("/v1/rooms/dm/messages?last=3&before={}", seqs[0]));
    assert!(top.is_empty(), "nothing under the first line: {top:?}");
    let (thread, _) = read(&format!(
        "/v1/seats/{SEAT}/messages?last=2&before={}",
        seqs[2]
    ));
    assert_eq!(
        thread,
        seqs[..2],
        "the seat's own thread pages the same way"
    );

    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/dm/messages?before=soon",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("invalid_query"), "{body}");
}

/// The seats routes are the owner's alone, a dark coordinator is `503 room_unreachable`, a
/// seat nobody knows is `404 no_seat`, and a seat on another box has no board in this store.
#[test]
fn the_seats_routes_are_owner_only_and_answer_by_name() {
    let _env = lock_env();
    let world = World::start("seats403", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("seats403");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    for (method, path, body) in [
        ("GET", "/v1/seats", None),
        ("GET", "/v1/seats/nowhere/todos", None),
        (
            "PATCH",
            "/v1/seats/nowhere/todos",
            Some(r#"{"content":"x","status":"completed"}"#),
        ),
        (
            "POST",
            "/v1/seats/nowhere/todos/answer",
            Some(r#"{"content":"x","question":"y","choice":1}"#),
        ),
        ("GET", "/v1/seats/nowhere/messages", None),
        (
            "POST",
            "/v1/seats/nowhere/messages",
            Some(r#"{"text":"hi"}"#),
        ),
        ("GET", "/v1/seats/events", None),
    ] {
        let (status, body) = call(addr, method, path, Some(TOKEN_B), body);
        assert_eq!(status, 403, "{method} {path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "not_owner", "{method} {path}: {body}");
    }
    let (status, body) = call(
        addr,
        "GET",
        "/v1/seats/nobody@lab2x1/todos",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "no_seat", "{body}");
    let _remote = seated(
        &room.socket(),
        "s-remote",
        letibot_room::Seat::Session,
        "lab9/s-remote",
        "remote",
    );
    let (status, body) = call(
        addr,
        "GET",
        "/v1/seats/lab9/s-remote/todos",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "no_board", "{body}");
    let missing = world.dir.path().join("no-room.sock");
    let dark = start_server_full(&world, None, None, Some(missing));
    for path in ["/v1/seats", "/v1/seats/events"] {
        let (status, body) = call(dark, "GET", path, Some(TOKEN_A), None);
        assert_eq!(status, 503, "{path}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "room_unreachable", "{path}: {body}");
    }
}

#[test]
fn the_marks_and_attention_routes_are_owner_only() {
    let _env = lock_env();
    let world = World::start("atown", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("atown");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    for (method, path, body) in [
        ("GET", "/v1/rooms/read", None),
        ("POST", "/v1/rooms/read", Some(r#"{"marks":{"host":1}}"#)),
        ("GET", "/v1/attention", None),
        (
            "POST",
            "/v1/attention/answer",
            Some(r#"{"seq":1,"text":"x"}"#),
        ),
    ] {
        let (status, body) = call(addr, method, path, Some(TOKEN_B), body);
        assert_eq!(status, 403, "{method} {path}: {body}");
    }
}

/// A mark stored by one request counts the next list's unread, moves only forward, and is the
/// caller's own: a `read=` query and the stored mark count from the later of the two.
#[test]
fn a_stored_read_mark_counts_unread_and_only_moves_forward() {
    let _env = lock_env();
    let world = World::start("rmstore", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmstore");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let mark = seat_says_n(&writer, "host", "read up to here", 0);
    seat_says_n(&writer, "host", "one", 1);
    seat_says_n(&writer, "host", "two", 2);

    let (status, body) = call(addr, "GET", "/v1/rooms/read", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"marks": {}})
    );

    let ack = format!(r#"{{"marks":{{"host":{mark},"dm:sam@box":3}}}}"#);
    let (status, body) = call(addr, "POST", "/v1/rooms/read", Some(TOKEN_A), Some(&ack));
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["marks"]["host"], mark, "{body}");
    assert_eq!(v["marks"]["dm:sam@box"], 3, "{body}");

    let (status, body) = call(addr, "GET", "/v1/rooms", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["rooms"][0]["unread_since_read"], 2, "{body}");
    assert_eq!(v["rooms"][0]["read_seq"], mark, "{body}");

    // Back is no move; a later query mark wins over the stored one.
    let (_, body) = call(
        addr,
        "POST",
        "/v1/rooms/read",
        Some(TOKEN_A),
        Some(r#"{"marks":{"host":0}}"#),
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["marks"]["host"], mark, "{body}");
    let (_, body) = call(
        addr,
        "GET",
        &format!("/v1/rooms?read=host:{}", mark + 1),
        Some(TOKEN_A),
        None,
    );
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["rooms"][0]["unread_since_read"], 1, "{body}");

    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/read",
        Some(TOKEN_A),
        Some(r#"{"host":1}"#),
    );
    assert_eq!(status, 400, "{body}");
}

/// A seat's `blocker` line is on the list until an operator line answers it in its thread; the
/// seat's own reply in that thread is not an answer.
#[test]
fn a_blocker_is_listed_until_the_operator_answers_in_its_thread() {
    let _env = lock_env();
    let world = World::start("atblock", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("atblock");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let seat_a = seat(&room.socket(), "s-blocked");
    let said = |id: &str, text: &str, kind: letibot_room::SayKind, thread: Option<u64>| -> u64 {
        match seat_a
            .request(&letibot_room::Request::Say {
                id: id.into(),
                room: "host".into(),
                text: text.into(),
                to: None,
                thread,
                refs: Vec::new(),
                attachments: Vec::new(),
                kind,
            })
            .expect("the line lands")
        {
            letibot_room::Response::Said { message, .. } => message.seq,
            other => panic!("the seat was refused: {other:?}"),
        }
    };
    let seq = said(
        "b-1",
        "the gate needs a key",
        letibot_room::SayKind::Blocker,
        None,
    );
    said("b-2", "still stuck", letibot_room::SayKind::Post, Some(seq));

    let blockers = |addr| -> Vec<Value> {
        let (status, body) = call(addr, "GET", "/v1/attention", Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["kind"] == "blocker")
            .cloned()
            .collect()
    };
    let listed = blockers(addr);
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["id"], format!("blocker:host:{seq}"));
    assert_eq!(listed[0]["seq"], seq);
    assert_eq!(listed[0]["room"], "host");
    assert_eq!(listed[0]["body"], "the gate needs a key");
    assert_eq!(listed[0]["answer"], "room");
    assert!(listed[0]["since_ms"].as_u64().unwrap_or(0) > 1_000_000_000_000);

    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(&format!(
            r#"{{"text":"the key is in the vault","thread":{seq}}}"#
        )),
    );
    assert_eq!(status, 201, "{body}");
    assert!(
        blockers(addr).is_empty(),
        "an answered blocker is off the list"
    );
}

/// A seat's board question is listed once, as the card it was relayed as and not again as a board
/// row; a row waiting on something outside the box is not listed: the operator cannot act on it.
#[test]
fn the_attention_list_has_each_card_once_and_no_external_wait() {
    let _env = lock_env();
    let waiting = TodoItem {
        content: "Land the deploy".into(),
        status: TodoStatus::Pending,
        by: TodoBy::Model,
        when: None,
        needs: vec![TodoNeed::External {
            what: "the forge review".into(),
            since_ms: Some(1_000),
        }],
        priority: None,
        raised_by: None,
    };
    let world = World::start_with_seat_board(
        "atcards",
        vec![Script::Text("unused".into())],
        SEAT,
        vec![asking_row(), waiting],
    );
    expose(&world);
    let req_id = wait_for_seat_ask(&world);
    let room = Coordinator::start("atcards");
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    let (status, body) = call(addr, "GET", "/v1/attention", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let items = v["items"].as_array().unwrap();
    let cards: Vec<&Value> = items.iter().filter(|i| i["kind"] == "card").collect();
    assert_eq!(cards.len(), 1, "{body}");
    assert_eq!(cards[0]["id"], format!("card:{req_id}"), "{body}");
    assert_eq!(cards[0]["card"]["req_id"], req_id.as_str(), "{body}");
    assert_eq!(cards[0]["model"], model_id(&world), "{body}");
    assert_eq!(cards[0]["answer"], "card", "{body}");
    assert!(
        !items.iter().any(|i| i["kind"] == "board"),
        "the relayed question is not listed twice: {body}"
    );
    assert!(
        !items.iter().any(|i| i["kind"] == "external"),
        "an external wait reads on its board: {body}"
    );
    assert!(!body.contains("Land the deploy"), "{body}");
    // Oldest first.
    let since: Vec<u64> = items
        .iter()
        .map(|i| i["since_ms"].as_u64().unwrap())
        .collect();
    assert!(since.windows(2).all(|w| w[0] <= w[1]), "{body}");
}

/// A row with a detail after its title, and longer than the relay keeps, is still listed once: the
/// card names the row by its shortened title, so the match is on the question.
#[test]
fn a_long_titled_rows_question_is_listed_once() {
    let _env = lock_env();
    let row = TodoItem {
        content: format!(
            "Secret-card e2e probe — {}",
            "after stack 11 the probe runs; ".repeat(6)
        ),
        ..asking_row()
    };
    let world = World::start_with_seat_board(
        "atlong",
        vec![Script::Text("unused".into())],
        SEAT,
        vec![row],
    );
    expose(&world);
    let req_id = wait_for_seat_ask(&world);
    let room = Coordinator::start("atlong");
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    let (status, body) = call(addr, "GET", "/v1/attention", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let items = v["items"].as_array().unwrap();
    let asking: Vec<&Value> = items.iter().filter(|i| i["body"] == QUESTION).collect();
    assert_eq!(asking.len(), 1, "one item per question: {body}");
    assert_eq!(asking[0]["id"], format!("card:{req_id}"), "{body}");
}

/// Backdate a seat board's last write, the way a seat gone for days left it.
fn age_seat_board(world: &World, seat: &str, days: u64) {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
        - (days * 24 * 3600 * 1000) as i64;
    Store::open(&world.store_path)
        .expect("the store")
        .connection()
        .execute_batch(&format!(
            "UPDATE seat_todo SET updated_ms = {at} WHERE seat = '{seat}'"
        ))
        .expect("backdated");
}

/// A seat that is not connected and whose board was last written over 3 days ago is left out of
/// the attention list; a fresh board, or an old board of a connected seat, is kept. The seat
/// listing keeps the connected seat with `stale: false`.
#[test]
fn the_attention_list_skips_a_stale_seats_board() {
    let _env = lock_env();
    const GONE: &str = "lab2x1/cc-0000dead-0000-4000-8000-000000000001";
    const FRESH: &str = "lab2x1/cc-0000f4e5-0000-4000-8000-000000000002";
    let world = World::start("atstale", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("atstale");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let _client = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    let store = Store::open(&world.store_path).expect("the store");
    for seat in [GONE, FRESH, SEAT] {
        store
            .put_seat_todos(seat, &[asking_row()])
            .expect("a board");
    }
    age_seat_board(&world, GONE, 37);
    age_seat_board(&world, SEAT, 37);

    let (status, body) = call(addr, "GET", "/v1/attention", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let seats: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "board")
        .filter_map(|i| i["seat_id"].as_str())
        .collect();
    assert!(
        !seats.contains(&GONE),
        "the stale board is left out: {body}"
    );
    assert!(seats.contains(&FRESH), "a fresh board is kept: {body}");
    assert!(seats.contains(&SEAT), "a connected seat is kept: {body}");

    let (status, body) = call(addr, "GET", "/v1/seats", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let cc = v["seats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == SEAT)
        .unwrap_or_else(|| panic!("the seat: {body}"));
    assert_eq!(cc["stale"], false, "connected is never stale: {body}");
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/seats/{SEAT}/todos"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["stale"], false, "{body}");
}

/// Each board row carries when it last changed, and a `job` or `pid` wait carries its process's
/// live state: a recorded job's end and exit code, a live pid, a gone pid, an unknown handle.
#[test]
fn a_seats_board_rows_carry_their_change_time_and_wait_states() {
    let _env = lock_env();
    let world = World::start("seatwait", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("seatwait");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let _client = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    let store = Store::open(&world.store_path).expect("the store");
    let mut waits = board_row("wait on the gate", TodoStatus::Pending, TodoBy::Model);
    waits.needs = vec![
        TodoNeed::Job {
            handle: "j1".into(),
        },
        TodoNeed::Job {
            handle: "j-none".into(),
        },
        TodoNeed::Pid {
            pid: std::process::id(),
            start: 0,
        },
        TodoNeed::Pid {
            pid: 0x7fff_fff0,
            start: 1,
        },
    ];
    store
        .put_seat_job(
            SEAT,
            &letibot_tokencore::store::SeatJob {
                handle: "j1".into(),
                command: "false".into(),
                cwd: "/".into(),
                name: String::new(),
                pid: 0x7fff_fff1,
                start: 1,
                log: String::new(),
                state: "exited 3".into(),
                started_ms: 1,
                ended_ms: 2,
                elapsed_ms: 1,
                produced: 0,
            },
        )
        .expect("the job");
    let before = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    store.put_seat_todos(SEAT, &[waits]).expect("the board");

    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/seats/{SEAT}/todos"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let row = &v["rows"][0];
    assert!(
        row["changed_ms"].as_u64().unwrap_or(0) >= before,
        "the row's own time: {body}"
    );
    let needs = row["needs"].as_array().expect("needs");
    assert_eq!(needs[0]["state"], "ended", "{body}");
    assert_eq!(needs[0]["exit_code"], 3, "{body}");
    assert_eq!(needs[0]["detail"], "exited 3", "{body}");
    assert_eq!(needs[1]["state"], "unknown", "{body}");
    assert_eq!(needs[2]["state"], "running", "this test's own pid: {body}");
    assert_eq!(needs[3]["state"], "ended", "{body}");
    assert!(needs[3].get("exit_code").is_none(), "{body}");

    let (status, body) = call(addr, "GET", "/v1/seats", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let cc = v["seats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == SEAT)
        .unwrap_or_else(|| panic!("the seat: {body}"));
    assert!(cc["open_rows"][0]["changed_ms"].is_u64(), "{body}");
}

// ---------------------------------------------------------------------------
// `GET /v1/sessions/{model}/history` - replaying a conversation
// ---------------------------------------------------------------------------

/// The page one history read answers, as parsed JSON; a non-200 fails with the body.
fn history(addr: SocketAddr, model: &str, query: &str) -> Value {
    let (status, body) = history_raw(addr, model, query);
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

fn history_raw(addr: SocketAddr, model: &str, query: &str) -> (u16, String) {
    call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/history{query}"),
        Some(TOKEN_A),
        None,
    )
}

/// The store lags the live log by a beat, so a history read waits for the row it is about rather
/// than answering a page that has not caught up.
fn wait_history(addr: SocketAddr, model: &str, needle: &str) -> Value {
    let mut page = Value::Null;
    wait_until(&format!("the history carries {needle}"), || {
        page = history(addr, model, "");
        page.to_string().contains(needle)
    });
    page
}

/// The model's first call of a turn: a real `read` of a real file in the session's workspace.
fn read_call() -> Script {
    Script::ToolCall {
        id: "call_read_1".into(),
        name: "read".into(),
        arguments: json!({ "path": "notes.txt" }),
    }
}

/// The turn every history test reads back: the person's prompt, a tool call, a question card
/// answered from the dock, and the model's reply that names the choice.
fn run_a_turn_with_a_question(world: &World, addr: SocketAddr, model: &str, prompt: &str) {
    std::fs::write(world.worktree.join("notes.txt"), "the first line\n").expect("the file");
    let (status, first) = chat(addr, model, prompt);
    assert_eq!(status, 200, "{first}");
    let (status, listed) = cards_of(addr, model);
    assert_eq!(status, 200, "{listed}");
    let req_id = listed["cards"][0]["req_id"]
        .as_str()
        .expect("the open question")
        .to_string();
    let (status, answered) = answer_card(addr, model, &req_id, json!({"choice": 2}));
    assert_eq!(status, 200, "{answered}");
    wait_until("the answered turn continued", || {
        assistant_said(world, "using-sqlite-marker")
    });
}

/// The rows a chat replays when it opens a session that already has a conversation: the four
/// things that happened, in the order they happened, and nothing else. The ask's own tool row and
/// the operator's answer row are the card's - not two more messages.
#[test]
fn the_history_replays_a_finished_turn_as_the_chat_drew_it() {
    let _env = lock_env();
    let world = World::start(
        "hist",
        vec![
            read_call(),
            ask_tool_call(),
            Script::Text("using-sqlite-marker".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    run_a_turn_with_a_question(&world, addr, &model, "start a question");

    let page = wait_history(addr, &model, "using-sqlite-marker");
    let mut keys: Vec<&str> = page
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["before", "items", "total"], "{page}");
    assert_eq!(page["before"], Value::Null, "the newest page has no cursor");
    assert_eq!(page["total"], 8, "{page}");

    let items = page["items"].as_array().expect("items");
    let roles: Vec<&str> = items
        .iter()
        .map(|i| i["role"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(roles, ["user", "tool", "card", "assistant"], "{items:#?}");
    assert_eq!(items[0]["text"], "start a question", "{items:#?}");
    assert_eq!(items[3]["text"], "using-sqlite-marker", "{items:#?}");
    // `seq` is the row's own place in the stored conversation: a skipped row keeps its number,
    // so the cursor a client pages by means the same thing on every page.
    let seqs: Vec<u64> = items
        .iter()
        .map(|i| i["seq"].as_u64().unwrap_or_default())
        .collect();
    assert_eq!(seqs, [0, 2, 5, 7], "{items:#?}");
    for item in items {
        assert!(item["ts"].as_u64().is_some_and(|t| t > 0), "{item}");
    }
    let mut item_keys: Vec<&str> = items[0]
        .as_object()
        .expect("an item")
        .keys()
        .map(String::as_str)
        .collect();
    item_keys.sort_unstable();
    assert_eq!(item_keys, ["role", "seq", "text", "ts", "turn_id"]);

    // A tool row is the same fenced block the live stream sends, target and output and all.
    let tool = fence_json(items[1]["text"].as_str().expect("tool text"), "tool")
        .expect("a letibot-tool fence");
    assert_eq!(tool["id"], "call_read_1", "{tool}");
    assert_eq!(tool["name"], "read", "{tool}");
    assert_eq!(tool["target"], "notes.txt", "{tool}");
    assert_eq!(tool["outcome"], "ok", "{tool}");
    assert_eq!(tool["output"], "     1| the first line\n", "{tool}");
    // Version 2, as the stream sends it: the arguments the model sent and their weight, the tool's
    // own words beside its id, and no `edits` and no `spill` for a read that changed nothing and
    // never left the row.
    assert_eq!(tool["version"], 1, "{tool}");
    assert_eq!(tool["args"], json!({ "path": "notes.txt" }), "{tool}");
    assert_eq!(tool["args_truncated"], false, "{tool}");
    assert_eq!(tool["label"], "Read", "{tool}");
    assert_eq!(tool["output_truncated"], false, "{tool}");
    assert!(
        tool.get("edits").is_none(),
        "a read changes no file: {tool}"
    );
    assert!(tool.get("spill").is_none(), "nothing spilled: {tool}");
    assert!(
        items[1]["text"]
            .as_str()
            .expect("tool text")
            .contains("> read: notes.txt - ok"),
        "the fallback line is the stream's own: {}",
        items[1]["text"]
    );

    // The question is one settled card: its ladder, and what the person answered as its note.
    let card = fence_json(items[2]["text"].as_str().expect("card text"), "card")
        .expect("a letibot-card fence");
    assert_eq!(card["kind"], "question", "{card}");
    assert_eq!(
        card["body"], "which database should the migration target?",
        "{card}"
    );
    assert_eq!(card["settled"], true, "{card}");
    assert_eq!(card["note"], "sqlite", "{card}");
    assert_eq!(card["options"][0]["label"], "postgres", "{card}");
    assert_eq!(card["options"][1]["label"], "sqlite", "{card}");
    // The ask's own tool row is not a message of its own, and neither is the answer row.
    let said = page.to_string();
    assert!(
        !said.contains("this answer is attributed to"),
        "the ask's tool row stays out of the replay: {said}"
    );
    assert_eq!(
        items
            .iter()
            .filter(|i| i["role"] == "user" && i["text"] == "sqlite")
            .count(),
        0,
        "the answer is the card's note, not a second message: {items:#?}"
    );

    // The whole page is the contract LibreChat replays.
    assert_golden(
        "history-turn.json",
        &reply(200, &normalise(&page.to_string(), &volatile(&world))),
    );
}

/// The whole of the first `letibot-<tag>` block in a message - the fence, its JSON and the
/// fallback markers - which is what a client renders, not only the contract inside it.
fn fence_block(body: &str, tag: &str) -> Option<String> {
    let at = body.find(&format!("```letibot-{tag}\n"))?;
    let rest = &body[at..];
    let end = rest.find(head_api::FALLBACK_END)? + head_api::FALLBACK_END.len();
    Some(rest[..end].to_string())
}

/// A replayed tool row is the fence the live stream sent for that call, byte for byte: both readers
/// hand the same stored row to `tool_fence`. The row carries its announcement's clock into
/// `created_at`, so `started_ms` matches however long the store write takes.
#[test]
fn a_history_tool_row_is_the_fence_the_stream_sent_for_that_call() {
    let _env = lock_env();
    let world = World::start(
        "histfence",
        vec![read_call(), Script::Text("done-marker".into())],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    std::fs::write(world.worktree.join("notes.txt"), "the first line\n").expect("the file");
    let (status, body) = chat(addr, &model, "read the file");
    assert_eq!(status, 200, "{body}");
    wait_until("the turn answered", || {
        assistant_said(&world, "done-marker")
    });
    let sent = fence_block(&streamed_content(&sse_chunks(&body)), "tool")
        .expect("the stream sent a tool fence");

    let page = wait_history(addr, &model, "done-marker");
    let items = page["items"].as_array().expect("items");
    let row = items
        .iter()
        .find(|i| i["role"] == "tool")
        .expect("a tool row in the page");
    let replayed = row["text"].as_str().expect("the row's text");
    assert_eq!(replayed, sent);
    // The clock the test is about is on the fence, and it is one number: a call that ran carries
    // its start, and the replay of the same row carries the same start to the millisecond.
    let streamed = fence_json(&sent, "tool").expect("the streamed fence's contract");
    assert!(
        streamed["started_ms"].is_u64(),
        "a call that ran says when it started: {streamed}"
    );
    let replayed = fence_json(replayed, "tool").expect("the replayed fence's contract");
    assert_eq!(replayed["started_ms"], streamed["started_ms"]);
}

/// The turn a row belongs to is named by the row that opened it: every row of one turn shares it,
/// a second chat opens its own, and the store keeps nothing finer than that.
#[test]
fn a_history_row_carries_the_turn_that_opened_it() {
    let _env = lock_env();
    let world = World::start(
        "histturn",
        vec![
            read_call(),
            ask_tool_call(),
            Script::Text("using-sqlite-marker".into()),
            Script::Text("second-turn-marker".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    run_a_turn_with_a_question(&world, addr, &model, "start a question");

    let page = wait_history(addr, &model, "using-sqlite-marker");
    let items = page["items"].as_array().expect("items");
    let first = items[0]["turn_id"].as_str().expect("a turn id");
    assert!(!first.is_empty(), "{items:#?}");
    assert!(
        items.iter().all(|i| i["turn_id"].as_str() == Some(first)),
        "one turn, one id: {items:#?}"
    );

    let (status, second) = chat(addr, &model, "and again");
    assert_eq!(status, 200, "{second}");
    wait_until("the second turn answered", || {
        assistant_said(&world, "second-turn-marker")
    });
    let page = wait_history(addr, &model, "second-turn-marker");
    let items = page["items"].as_array().expect("items");
    let last = items.last().expect("the newest item");
    let second_turn = last["turn_id"].as_str().expect("a turn id");
    assert_ne!(second_turn, first, "{items:#?}");
    assert_eq!(
        items
            .iter()
            .filter(|i| i["turn_id"].as_str() == Some(second_turn) && i["of"] != "offer")
            .count(),
        2,
        "the second chat is its prompt and its reply: {items:#?}"
    );
}

/// A page is the newest rows, the items in it oldest first, and the cursor is the row the next
/// page ends at. Paging to the start walks the same conversation one page answers at once.
#[test]
fn the_history_pages_back_from_the_newest_row() {
    let _env = lock_env();
    let world = World::start(
        "histpage",
        vec![
            read_call(),
            ask_tool_call(),
            Script::Text("using-sqlite-marker".into()),
            Script::Text("second-turn-marker".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    run_a_turn_with_a_question(&world, addr, &model, "start a question");
    let (status, second) = chat(addr, &model, "and again");
    assert_eq!(status, 200, "{second}");
    wait_until("the second turn answered", || {
        assistant_said(&world, "second-turn-marker")
    });
    let full = wait_history(addr, &model, "second-turn-marker");
    let total = full["total"].as_u64().expect("total");
    let all = full["items"].as_array().expect("items");

    // One row a page, to the start: the walk sees every page, and `total` does not move.
    let mut pages = vec![history(addr, &model, "?limit=1")];
    while let Some(before) = pages.last().expect("a page")["before"].as_u64() {
        let page = history(addr, &model, &format!("?before={before}&limit=1"));
        assert_eq!(page["total"].as_u64(), Some(total), "total moved mid-walk");
        assert!(
            page["before"].as_u64().is_none_or(|n| n < before),
            "cursors go backwards: {before} then {page}"
        );
        pages.push(page);
        assert!(pages.len() <= 64, "the walk did not end: {pages:#?}");
    }
    assert_eq!(pages.len(), total as usize, "one row per page");
    assert_eq!(
        pages.last().expect("the oldest page")["before"],
        Value::Null,
        "the oldest page closes the walk"
    );
    let mut walked: Vec<Value> = Vec::new();
    for page in pages.iter().rev() {
        walked.extend(page["items"].as_array().expect("items").iter().cloned());
    }
    assert_eq!(
        walked, *all,
        "paging walks the conversation one page answers"
    );

    // A page wider than the newest rows still answers them oldest first, and says what is left.
    let page = history(addr, &model, "?limit=4");
    assert_eq!(page["total"], total, "{page}");
    assert_eq!(page["before"], total - 4, "{page}");
    let roles: Vec<&str> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["role"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        roles,
        ["assistant", "user", "notice", "assistant"],
        "{page}"
    );
    assert_golden(
        "history-page.json",
        &reply(200, &normalise(&page.to_string(), &volatile(&world))),
    );
}

/// The number a chat holds between reads has to grow with the session, not restart with its newest
/// transcript. A reseat or a compaction writes a new transcript whose rows are numbered from 0, and
/// a letichat chat that held `812` - a row of the transcript a 12-29 reseat replaced - read nothing
/// for the two days after it, because every row written since was below the cursor it paged by.
#[test]
fn a_history_cursor_outlives_the_transcript_a_reseat_wrote() {
    let _env = lock_env();
    // Three turns before the fork, so the transcript it replaces is LONGER than the fork. That is
    // the shape that freezes a chat: a cursor above every ordinal the new transcript can hand out.
    let world = World::start(
        "histfork",
        vec![
            Script::Text("first-the-record".into()),
            Script::Text("second-the-record".into()),
            Script::Text("last-before-the-fork".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    for (prompt, marker) in [
        ("what is in the record so far", "first-the-record"),
        ("and now", "second-the-record"),
        ("and one more time", "last-before-the-fork"),
    ] {
        let (status, first) = chat(addr, &model, prompt);
        assert_eq!(status, 200, "{first}");
        wait_until("the turn is answered", || assistant_said(&world, marker));
    }

    // The cursor a chat keeps is the newest `seq` of the page it last read: what it asks "after"
    // on every later read, for as long as the conversation runs.
    let before = wait_history(addr, &model, "last-before-the-fork");
    let held = before["items"]
        .as_array()
        .expect("items")
        .last()
        .expect("a row")["seq"]
        .as_u64()
        .expect("a row number");

    // What a restart and a reseat leave in the record: a NEW transcript, the tail carried into it,
    // the daemon's two rows, and the reply after them.
    let store = Store::open(&world.store_path).expect("the store");
    let parent = store
        .current_transcript_id(&world.session)
        .expect("the store answers")
        .expect("the session has a transcript");
    let rows_before = store.item_count(&parent).expect("the rows written so far");
    assert!(
        rows_before > 3,
        "a fork shorter than the transcript it replaces is the only shape that freezes a chat: \
         {rows_before} rows before it"
    );
    let tokens = vec![7u32, 8, 9];
    let prefix_id = store
        .put_stable_prefix(&letibot_tokencore::store::StablePrefixRecord {
            dialect_sha: String::new(),
            system: "you are letibot".into(),
            tools_json: Vec::new(),
            h_init: letibot_tokencore::hash_tokens(&tokens),
            tokens: tokens.clone(),
            vocab_source: "/m.gguf".into(),
            effort: None,
        })
        .expect("a prefix to continue on");
    let fork = format!("{}#reseat", world.session);
    store
        .put_fork(&fork, &world.session, &prefix_id, &parent, rows_before)
        .expect("the reseat's transcript");
    let carried: Vec<TranscriptItem> = vec![
        // The daemon's own two rows, as the wall writes them when a restart is followed by a
        // reseat, then the reply that closes the turn the restart opened.
        TranscriptItem::User {
            parts: vec![UserPart::Text {
                text: "[restart] The daemon restarted (down 1s). Nothing was running.".into(),
            }],
            speaker: letibot_transcript::Speaker::Agent,
        },
        TranscriptItem::User {
            parts: vec![UserPart::Text {
                text: "[reseat] Your system prompt and tools were updated.".into(),
            }],
            speaker: letibot_transcript::Speaker::Agent,
        },
        TranscriptItem::Assistant {
            text: "after-the-fork".into(),
            tool_calls: vec![],
            truncated: false,
        },
    ];
    let mut ledger = letibot_tokencore::TokenLedger::new(&fork, &tokens).expect("a ledger");
    for (seq, item) in carried.iter().enumerate() {
        let row_tokens = vec![seq as u32 + 2];
        let row = ledger
            .append(&format!("r{seq}"), &row_tokens)
            .expect("the chain")
            .clone();
        store
            .append_item(&fork, seq as u32, item, &row, &row_tokens)
            .expect("a row of the new transcript");
    }

    // The chat opens again. The newest row is the reply after the fork, newest last, and it is
    // still above the cursor the chat holds - which is the whole of what a frozen chat lost.
    let after = wait_history(addr, &model, "after-the-fork");
    let items = after["items"].as_array().expect("items");
    let newest = items.last().expect("a row");
    assert_eq!(
        newest["text"].as_str().expect("a row of text"),
        "after-the-fork",
        "{after}"
    );
    let seq = newest["seq"].as_u64().expect("a row number");
    assert!(
        seq > held,
        "a chat that holds {held} reads nothing above it: {after}"
    );
    let grew = after["total"].as_u64().expect("a row count");
    let was = before["total"].as_u64().expect("a row count");
    assert!(grew > was, "the conversation grew; the page says it shrank");
    // The three rows written after the last page are the session's next three, not the fork's 0, 1
    // and 2: the count carries what the fork replaced, and the newest row is the newest ordinal.
    assert_eq!(grew, was + 3, "{after}");
    assert_eq!(seq, grew - 1, "{after}");
}

/// A board question is the dock's, not the conversation's: it rides a session's open decisions and
/// is never written into its transcript, so a chat replaying the session draws no card for it and
/// never sees the seat's id.
#[test]
fn a_board_question_is_not_a_card_in_the_history() {
    let _env = lock_env();
    let world = World::start_with_seat_board(
        "histboard",
        vec![Script::Text("still-here".into())],
        SEAT,
        vec![asking_row()],
    );
    expose(&world);
    let board = wait_for_seat_ask(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, first) = chat(addr, &model, "are you there");
    assert_eq!(status, 200, "{first}");

    let page = wait_history(addr, &model, "are you there");
    let roles: Vec<&str> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["role"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(roles, ["user", "assistant"], "{page}");
    let said = page.to_string();
    assert!(
        !said.contains("letibot-card"),
        "the relayed board question is not replayed: {said}"
    );
    assert!(
        !said.contains("seat-ask") && !said.contains(SEAT),
        "a chat never sees a seat's id: {said}"
    );
    assert!(
        world
            .registry
            .get(&world.session)
            .expect("the hub")
            .snapshot()
            .open_decisions
            .iter()
            .any(|d| d.req_id == board),
        "the board question is still open - the history is empty of it, not because it closed"
    );
}

/// The history is the owner's route, on the owner's door, and reads a cursor by name: a token
/// that may chat may not read the log back, and a page or cursor that is not a row number is
/// refused rather than guessed at.
#[test]
fn the_history_is_the_owner_s_and_reads_its_query_by_name() {
    let _env = lock_env();
    let world = World::start("hdoor", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);

    // A page of a session this token may not see.
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/history"),
        Some(TOKEN_B),
        None,
    );
    assert_eq!(status, 403, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["error"]["code"], "not_owner", "{body}");
    assert_golden(
        "history-403-not-owner.json",
        &normalise(&reply(status, &body), &volatile(&world)),
    );

    // A session with nothing in it yet answers an empty page, and the full id addresses as well
    // as the model id does.
    let page = history(addr, &model, "");
    assert_eq!(page["items"].as_array().expect("items").len(), 0, "{page}");
    assert_eq!(page["before"], Value::Null, "{page}");
    assert_eq!(history(addr, &world.session, "")["total"], 0);

    // A model this box does not expose.
    let (status, body) = history_raw(addr, "nosuchmodel@testbox", "");
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("no exposed session"), "{body}");

    // A cursor that is not a row, and a page that is not a count: said, not guessed.
    for query in ["?before=last-week", "?before=", "?limit=0", "?limit=many"] {
        let (status, body) = history_raw(addr, &model, query);
        assert_eq!(status, 400, "{query}: {body}");
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["error"]["code"], "bad_request", "{query}: {body}");
    }
    // A page wider than the ceiling is clamped to it, not refused.
    let (status, body) = history_raw(addr, &model, "?limit=100000");
    assert_eq!(status, 200, "{body}");

    // The route is a read, and one path segment deep.
    let (status, body) = call(
        addr,
        "POST",
        &format!("/v1/sessions/{model}/history"),
        Some(TOKEN_A),
        Some("{}"),
    );
    assert_eq!(status, 405, "{body}");
    let (status, body) = history_raw(addr, "one/two", "");
    assert_eq!(status, 404, "{body}");
}

// ---------------------------------------------------------------------------
// A chat sees a session's subagents and its todo board.
// ---------------------------------------------------------------------------

/// The dialect a stored child's transcript is written under: the store only asks that the row's
/// prefix names one.
const CHILD_DIALECT: &str = "d";

/// One JSON reply, parsed: these routes answer JSON and no SSE.
fn json_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> (u16, Value) {
    let (status, text) = call(addr, method, path, token, body);
    (
        status,
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}")),
    )
}

/// A child session this daemon does not hold: its row names `parent`, and `rows` are its
/// conversation. Written the way the ledger's own restore reads them back, so a `Peek` of the
/// child answers the same rows a live hub would.
fn stored_child(world: &World, parent: &str, id: &str, title: &str, rows: &[TranscriptItem]) {
    use letibot_tokencore::ledger::{LedgerRow, chain, hash_tokens};
    use letibot_tokencore::store::StablePrefixRecord;
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: id.into(),
            title: Some(title.into()),
            model_id: "glm".into(),
            dialect_sha: CHILD_DIALECT.into(),
            workspace_root: world.worktree(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: Some(parent.into()),
        })
        .expect("the child's session row");
    let tokens = vec![7u32, 8, 9];
    let prefix_id = store
        .put_stable_prefix(&StablePrefixRecord {
            dialect_sha: CHILD_DIALECT.into(),
            system: "you are letibot".into(),
            tools_json: Vec::new(),
            tokens: tokens.clone(),
            h_init: hash_tokens(&tokens),
            vocab_source: "test".into(),
            effort: None,
        })
        .expect("the child's prefix");
    let transcript = format!("{id}#t0");
    store
        .put_transcript(&transcript, id, &prefix_id)
        .expect("the child's transcript");
    let mut h = hash_tokens(&tokens);
    let mut offset = tokens.len() as u32;
    for (i, item) in rows.iter().enumerate() {
        let row_tokens = vec![100 + i as u32, 200 + i as u32];
        h = chain(&h, &row_tokens);
        store
            .append_item(
                &transcript,
                i as u32,
                item,
                &LedgerRow {
                    item_id: format!("{transcript}.{i}"),
                    tok_offset: offset,
                    tok_len: row_tokens.len() as u32,
                    h_k: h,
                },
                &row_tokens,
            )
            .expect("a row on the child's transcript");
        offset += row_tokens.len() as u32;
    }
}

fn child_user(text: &str) -> TranscriptItem {
    TranscriptItem::User {
        speaker: Default::default(),
        parts: vec![UserPart::Text { text: text.into() }],
    }
}

fn child_said(text: &str) -> TranscriptItem {
    TranscriptItem::Assistant {
        text: text.into(),
        tool_calls: Vec::new(),
        truncated: false,
    }
}

/// The board the daemon answers `ListTodos` from is the store's, so the rows are seeded there.
fn put_board(world: &World, rows: &[TodoItem]) {
    Store::open(&world.store_path)
        .expect("the store")
        .put_todos(&world.session, rows)
        .expect("the session's board");
}

fn board_row(content: &str, status: TodoStatus, by: TodoBy) -> TodoItem {
    TodoItem {
        content: content.into(),
        status,
        by,
        when: None,
        needs: Vec::new(),
        priority: None,
        raised_by: None,
    }
}

fn board(world: &World) -> Vec<TodoItem> {
    Store::open(&world.store_path)
        .expect("the store")
        .todos(&world.session)
        .expect("the session's board")
}

/// The children a session spawned, as the subagent pane lists them - the same session list
/// the pane folds, so the two cannot disagree about who is a child.
#[test]
fn the_children_route_lists_the_sessions_subagents() {
    let _env = lock_env();
    let world = World::start("kids", vec![Script::Text("ok".into())]);
    expose(&world);
    stored_child(
        &world,
        &world.session,
        "s-head-child",
        "survey the tree",
        &[
            child_user("map the crates"),
            child_said("eleven crates, three seams."),
        ],
    );
    stored_child(
        &world,
        "s-somebody-elses-session",
        "s-head-foreign",
        "another session's child",
        &[child_said("not yours")],
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, v) = json_call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/children"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{v}");
    let kids = v["children"].as_array().expect("a children list");
    assert_eq!(
        kids.iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["s-head-child"],
        "only this session's own children: {v}"
    );
    let kid = &kids[0];
    assert_eq!(kid["title"], "survey the tree", "{v}");
    assert_eq!(kid["state"], "done", "its last row is an answer: {v}");
    assert!(
        kid["started_ms"].as_u64().unwrap_or(0) > 0,
        "the pane's row is stamped: {v}"
    );
    assert_eq!(
        kid["last_message_preview"], "eleven crates, three seams.",
        "{v}"
    );
    assert_golden(
        "children-200.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );

    // An unknown model is the same 404 every other session route gives.
    let (status, v) = json_call(
        addr,
        "GET",
        "/v1/sessions/nobody@host/children",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{v}");
    assert_eq!(v["error"]["code"], "no_session", "{v}");
}

/// A DeepSeek/Mia server echoes its call markup as text, and a stream splits the opener across
/// chunks: the row's preview is the words before the markup, never `<｜DSML｜ calls>`.
#[test]
fn a_childs_preview_is_the_words_before_the_call_markup() {
    let _env = lock_env();
    let world = World::start("kids-dsml", vec![Script::Text("ok".into())]);
    expose(&world);
    stored_child(
        &world,
        &world.session,
        "s-head-dsml",
        "read the notes",
        &[
            child_user("read the notes"),
            child_said(
                "Checking.\n\n<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"bash\">\n</｜DSML｜ calls>",
            ),
        ],
    );
    stored_child(
        &world,
        &world.session,
        "s-head-split",
        "read it again",
        &[
            child_user("read it again"),
            child_said("Reading the file. <｜DS"),
        ],
    );
    stored_child(
        &world,
        &world.session,
        "s-head-markup",
        "call a tool",
        &[
            child_user("call a tool"),
            child_said("<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"bash\">\n</｜DSML｜ calls>"),
        ],
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, v) = json_call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/children"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{v}");
    let kids = v["children"].as_array().expect("a children list");
    let kid = |id: &str| {
        kids.iter()
            .find(|k| k["id"] == id)
            .unwrap_or_else(|| panic!("no child {id}: {v}"))
    };
    let whole = kid("s-head-dsml");
    assert_eq!(whole["state"], "done", "{v}");
    assert_eq!(whole["last_message_preview"], "Checking.", "{v}");
    let split = kid("s-head-split");
    assert_eq!(split["state"], "done", "{v}");
    assert_eq!(split["last_message_preview"], "Reading the file.", "{v}");
    // Markup alone says nothing a person can read, so it is no finished answer either.
    let markup = kid("s-head-markup");
    assert_eq!(markup["state"], "stopped mid-turn", "{v}");
    assert_eq!(markup["last_message_preview"], "", "{v}");
}

/// One child's rows, rendered the way the completion stream renders them - the same
/// `tool_block` fence for a call - newest page first, with the cursor that reads on.
#[test]
fn the_child_page_route_renders_rows_and_pages_back() {
    let _env = lock_env();
    let world = World::start("kidpage", vec![Script::Text("ok".into())]);
    expose(&world);
    let rows = vec![
        child_user("read the readme"),
        TranscriptItem::Assistant {
            text: String::new(),
            tool_calls: vec![letibot_transcript::ToolCall {
                id: "call_kid_read".into(),
                name: "read".into(),
                arguments: r#"{"path":"README.md"}"#.into(),
            }],
            truncated: false,
        },
        TranscriptItem::ToolResult {
            call_id: "call_kid_read".into(),
            name: "read".into(),
            outcome: letibot_transcript::ToolOutcome::Ok,
            payload: "the readme, whole".into(),
            edits: Vec::new(),
            origin: None,
            media: None,
            ran_ms: None,
            decision: None,
            blobs: Vec::new(),
        },
        child_said("it says: run the gate."),
    ];
    stored_child(
        &world,
        &world.session,
        "s-head-pagekid",
        "read the readme",
        &rows,
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    let page = |query: &str| {
        json_call(
            addr,
            "GET",
            &format!("/v1/sessions/{model}/children/s-head-pagekid/transcript{query}"),
            Some(TOKEN_A),
            None,
        )
    };
    let (status, v) = page("");
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["child"], "s-head-pagekid", "{v}");
    let got = v["rows"].as_array().expect("a page of rows");
    assert_eq!(got.len(), 4, "{v}");
    assert_eq!(got[0]["kind"], "user", "{v}");
    assert_eq!(got[0]["text"], "read the readme", "{v}");
    assert_eq!(got[1]["kind"], "assistant", "{v}");
    assert_eq!(got[2]["kind"], "tool", "{v}");
    assert_eq!(got[2]["call_id"], "call_kid_read", "{v}");
    let block = got[2]["block"].as_str().unwrap();
    assert!(block.starts_with("```letibot-tool\n"), "{block}");
    let fence = fence_json(block, "tool").expect("the tool fence");
    assert_eq!(fence["name"], "read", "{fence}");
    assert_eq!(fence["outcome"], "ok", "{fence}");
    assert_eq!(fence["output"], "the readme, whole", "{fence}");
    assert_eq!(
        fence["args"]["path"], "README.md",
        "the arguments ride along: {fence}"
    );
    assert_eq!(got[3]["text"], "it says: run the gate.", "{v}");
    assert_eq!(v["next_before"], Value::Null, "nothing older: {v}");
    assert_eq!(v["total"], 4, "{v}");
    assert_golden(
        "child-transcript-200.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );

    // The newest page first, then the cursor back to the rows before it.
    let (status, v) = page("?limit=2");
    assert_eq!(status, 200, "{v}");
    let got = v["rows"].as_array().expect("a page of rows");
    assert_eq!(got.len(), 2, "{v}");
    assert_eq!(got[0]["kind"], "tool", "{v}");
    assert_eq!(got[1]["text"], "it says: run the gate.", "{v}");
    assert_eq!(v["next_before"], 2, "row 2 is the oldest on this page: {v}");
    let (status, v) = page("?limit=2&before=2");
    assert_eq!(status, 200, "{v}");
    let got = v["rows"].as_array().expect("a page of rows");
    assert_eq!(got.len(), 2, "{v}");
    assert_eq!(got[0]["text"], "read the readme", "{v}");
    assert_eq!(
        v["next_before"],
        Value::Null,
        "the top of the transcript: {v}"
    );
}

/// A child is read through the session that spawned it, and no other.
#[test]
fn a_child_that_is_not_this_sessions_is_404() {
    let _env = lock_env();
    let world = World::start("kid404", vec![Script::Text("ok".into())]);
    expose(&world);
    stored_child(
        &world,
        "s-somebody-elses-session",
        "s-head-foreign",
        "another session's child",
        &[child_said("not yours")],
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    for child in ["s-head-foreign", "s-never-spawned"] {
        let (status, v) = json_call(
            addr,
            "GET",
            &format!("/v1/sessions/{model}/children/{child}/transcript"),
            Some(TOKEN_A),
            None,
        );
        assert_eq!(status, 404, "{child}: {v}");
        assert_eq!(v["error"]["code"], "no_child", "{child}: {v}");
    }
    let (_, v) = json_call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/children/s-head-foreign/transcript"),
        Some(TOKEN_A),
        None,
    );
    assert_golden(
        "child-transcript-404.json",
        &normalise(&reply(404, &v.to_string()), &volatile(&world)),
    );
}

/// The board as the pane draws it - the row's words, its state, its author, what waits on it.
#[test]
fn the_todos_route_reads_the_boards_rows() {
    let _env = lock_env();
    let world = World::start("boardrd", vec![Script::Text("ok".into())]);
    expose(&world);
    put_board(
        &world,
        &[
            TodoItem {
                needs: vec![TodoNeed::Row {
                    content: "Write the golden".into(),
                }],
                ..board_row("Draft the route", TodoStatus::InProgress, TodoBy::Model)
            },
            board_row("Write the golden", TodoStatus::Pending, TodoBy::Operator),
        ],
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, v) = json_call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/todos"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{v}");
    let rows = v["todos"].as_array().expect("a board");
    assert_eq!(rows.len(), 2, "{v}");
    assert_eq!(rows[0]["content"], "Draft the route", "{v}");
    assert_eq!(rows[0]["status"], "in_progress", "{v}");
    assert_eq!(rows[0]["by"], "model", "{v}");
    assert_eq!(rows[0]["needs"][0]["kind"], "row", "{v}");
    assert_eq!(rows[1]["by"], "operator", "{v}");
    assert_golden(
        "todos-200.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
}

/// A chat's own row is the operator's half of the board, and `PATCH` moves its state - the
/// same two doors the TUI's board uses, and no other author's rows are touched.
#[test]
fn a_chat_adds_its_own_row_and_moves_its_status() {
    let _env = lock_env();
    // The model writes its own row with its own tool: the half the chat's write must not disturb is
    // the board the DAEMON holds, not one the test drew into the store behind its back - a write
    // flushes the whole board, and a model row only it never held would be erased by it.
    let world = World::start(
        "boardrw",
        vec![
            Script::ToolCall {
                id: "call_plan".into(),
                name: "todo_write".into(),
                arguments: json!({
                    "todos": [{"content": "The model's own plan", "status": "pending"}]
                }),
            },
            Script::Text("planned".into()),
        ],
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "plan the work");
    assert_eq!(status, 200, "{body}");
    wait_until("the model's row is on the board", || {
        board(&world)
            .iter()
            .any(|t| t.content == "The model's own plan" && t.by == TodoBy::Model)
    });
    let (status, v) = json_call(
        addr,
        "POST",
        &format!("/v1/sessions/{model}/todos"),
        Some(TOKEN_A),
        Some(r#"{"content":"Pin the card dock"}"#),
    );
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["accepted"], true, "{v}");
    assert_eq!(v["by"], "operator", "{v}");
    assert_eq!(v["status"], "pending", "the default is an undone row: {v}");
    assert_golden(
        "todos-post-202.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
    wait_until("the row reaches the board", || {
        board(&world).iter().any(|t| {
            t.content == "Pin the card dock"
                && t.by == TodoBy::Operator
                && t.status == TodoStatus::Pending
        })
    });

    let (status, v) = json_call(
        addr,
        "PATCH",
        &format!("/v1/sessions/{model}/todos"),
        Some(TOKEN_A),
        Some(r#"{"content":"Pin the card dock","status":"completed"}"#),
    );
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["status"], "completed", "{v}");
    wait_until("the row's state reaches the board", || {
        board(&world)
            .iter()
            .any(|t| t.content == "Pin the card dock" && t.status == TodoStatus::Completed)
    });
    let (status, v) = json_call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/todos"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{v}");
    let rows = v["todos"].as_array().expect("a board");
    assert_eq!(rows.len(), 2, "the model's row survived the write: {v}");
    assert_eq!(rows[0]["content"], "The model's own plan", "{v}");
}

/// A model row is the model's. The chat may read it and may not move it.
#[test]
fn a_models_todo_row_is_not_the_chats_to_move() {
    let _env = lock_env();
    let world = World::start("board403", vec![Script::Text("ok".into())]);
    expose(&world);
    put_board(
        &world,
        &[board_row(
            "The model's own plan",
            TodoStatus::Pending,
            TodoBy::Model,
        )],
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, v) = json_call(
        addr,
        "PATCH",
        &format!("/v1/sessions/{model}/todos"),
        Some(TOKEN_A),
        Some(r#"{"content":"The model's own plan","status":"completed"}"#),
    );
    assert_eq!(status, 403, "{v}");
    assert_eq!(v["error"]["code"], "not_yours", "{v}");
    assert_golden(
        "todos-patch-403-not-yours.json",
        &normalise(&reply(status, &v.to_string()), &volatile(&world)),
    );
    assert_eq!(
        board(&world)[0].status,
        TodoStatus::Pending,
        "a refused write moved nothing"
    );

    // Words no row carries are not a row, and not an invitation to add one.
    let (status, v) = json_call(
        addr,
        "PATCH",
        &format!("/v1/sessions/{model}/todos"),
        Some(TOKEN_A),
        Some(r#"{"content":"No such row","status":"completed"}"#),
    );
    assert_eq!(status, 404, "{v}");
    assert_eq!(v["error"]["code"], "no_row", "{v}");
}

/// Every route under `/v1/sessions/` is the owner's alone, the Stop button excepted.
#[test]
fn a_non_owner_is_403_on_the_children_and_board_routes() {
    let _env = lock_env();
    let world = World::start("kidown", vec![Script::Text("ok".into())]);
    expose(&world);
    stored_child(
        &world,
        &world.session,
        "s-head-child",
        "survey the tree",
        &[child_said("done")],
    );
    let addr = start_server(&world);
    let model = model_id(&world);
    for (method, path, body) in [
        ("GET", format!("/v1/sessions/{model}/children"), None),
        (
            "GET",
            format!("/v1/sessions/{model}/children/s-head-child/transcript"),
            None,
        ),
        ("GET", format!("/v1/sessions/{model}/todos"), None),
        (
            "POST",
            format!("/v1/sessions/{model}/todos"),
            Some(r#"{"content":"not yours"}"#),
        ),
        (
            "PATCH",
            format!("/v1/sessions/{model}/todos"),
            Some(r#"{"content":"x","status":"completed"}"#),
        ),
    ] {
        let (status, v) = json_call(addr, method, &path, Some(TOKEN_B), body);
        assert_eq!(status, 403, "{method} {path}: {v}");
        assert_eq!(v["error"]["code"], "not_owner", "{method} {path}: {v}");
    }
}

// ── What a tool made that is not text ───────────────────────────────────────

/// A GET whose answer is bytes rather than text. `call` hands back a `String`, which a PNG is
/// not: this keeps the header block and the body apart without decoding either.
fn get_bytes(addr: SocketAddr, path: &str, token: &str) -> (u16, String, Vec<u8>) {
    let mut stream = request(addr, "GET", path, Some(token), None);
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).expect("read the answer");
    let at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a header end");
    let head = String::from_utf8_lossy(&raw[..at]).to_ascii_lowercase();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, head, raw[at + 4..].to_vec())
}

/// The media id one fence names, or the panic a chat without it is.
fn media_id(fence: &Value, item: usize) -> String {
    fence["items"][item]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("every media item has an id: {fence}"))
        .to_string()
}

/// A tetrahedron as ASCII STL: small enough to pin in a test, real enough for `model/stl`.
const CUBE_STL: &str = "solid tetra\n facet normal 0 0 1\n  outer loop\n   vertex 0 0 1\n   vertex 0 1 0\n   vertex 1 0 0\n  endloop\n endfacet\nendsolid tetra\n";

/// A chat that never named `letibot-media` reads the picture as its plain line: no fence it would
/// draw as raw JSON and no fallback markers it would draw as text.
#[test]
fn a_chat_that_reads_no_media_fence_gets_the_plain_line_alone() {
    let _env = lock_env();
    let png = letibot_transcript::testing::png(8, 8);
    let world = World::start(
        "mediaplain",
        vec![
            Script::ToolCall {
                id: "call_read_pic".into(),
                name: "read".into(),
                arguments: json!({"path": "shot.png"}),
            },
            Script::Text("done-marker".into()),
        ],
    );
    std::fs::write(world.worktree.join("shot.png"), &png).expect("write the picture");
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat_plain(addr, &model, "what is in shot.png");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    assert!(fence_jsons(&content, "media").is_empty(), "{content}");
    // The tool fence keeps its own fallback; the media line stands outside any fallback block.
    let at = content.find("media: ").expect("the plain media line");
    let before = &content[..at];
    assert!(
        before.rfind("letibot:fallback:start") <= before.rfind("letibot:fallback:end"),
        "the media line is not inside a fallback block: {content}"
    );
    assert!(
        content.contains("shot.png"),
        "the plain line names the picture: {content}"
    );
}

/// A picture a tool read is a `letibot-media` fence after that call's own tool fence: it names
/// the item and carries no byte of it, and the bytes come from the media route as the mime the
/// row sniffed them as. The owner alone may ask, and an id this session does not hold is no route.
#[test]
fn a_picture_a_tool_read_lands_in_a_media_fence_and_the_route_streams_its_bytes() {
    let _env = lock_env();
    let png = letibot_transcript::testing::png(8, 8);
    let world = World::start(
        "mediaimage",
        vec![
            Script::ToolCall {
                id: "call_read_pic".into(),
                name: "read".into(),
                arguments: json!({"path": "shot.png"}),
            },
            Script::Text("done-marker".into()),
        ],
    );
    std::fs::write(world.worktree.join("shot.png"), &png).expect("write the picture");
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "what is in shot.png");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));

    let fences = fence_jsons(&content, "media");
    assert_eq!(
        fences.len(),
        1,
        "one media fence for the one picture: {content}"
    );
    let fence = &fences[0];
    assert_eq!(fence["version"], 1, "{fence}");
    assert_eq!(fence["call_id"], "call_read_pic", "{fence}");
    let item = &fence["items"][0];
    assert_eq!(item["kind"], "image", "{item}");
    assert_eq!(item["mime"], "image/png", "{item}");
    assert_eq!(item["name"], "shot.png", "{item}");
    assert_eq!(item["bytes"], png.len() as u64, "{item}");
    assert_eq!(item["width"], 8, "{item}");
    assert_eq!(item["height"], 8, "{item}");
    let id = media_id(fence, 0);
    assert!(id.starts_with("m-") && id.len() >= 12, "an opaque id: {id}");
    assert!(
        !id.contains('/') && !id.contains(".png"),
        "an id is not a path: {id}"
    );
    // The fence is a pointer, never a payload: the base64 stays in the row.
    assert!(
        !content.contains("data:image") && !content.contains("base64"),
        "the fence carried bytes inline: {content}"
    );
    // It follows the tool fence of the call that produced it.
    let tool_at = content
        .find("\"id\":\"call_read_pic\"")
        .expect("the tool fence of the read");
    let media_at = content
        .find("\"call_id\":\"call_read_pic\"")
        .expect("the media fence of the read");
    assert!(media_at > tool_at, "the media fence came first: {content}");
    assert!(
        content.contains("> media: shot.png"),
        "the plain-text fallback says it too: {content}"
    );
    assert_golden(
        "completion-tool-media-image.sse",
        &normalise(&body, &volatile(&world)),
    );

    let route = format!("/v1/sessions/{model}/media/{id}");
    let (status, head, got) = get_bytes(addr, &route, TOKEN_A);
    assert_eq!(status, 200, "{head}");
    assert!(head.contains("content-type: image/png"), "{head}");
    assert_eq!(
        got, png,
        "the route streamed other bytes than the tool read"
    );

    // A token that is not the owner's never sees the bytes.
    let (status, body) = call(addr, "GET", &route, Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("not_owner"), "{body}");
    // An id this session holds no media for is not here.
    let (status, body) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/media/m-000000000000000000000000"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("no_media"), "{body}");
    assert_golden("media-404-no-media.json", &reply(status, &body));
}

/// One request with headers of the caller's own and raw bytes: the head lowercased, the body bytes.
fn raw_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n"
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).expect("write head");
    s.write_all(body).expect("write body");
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read the answer");
    let at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a header end");
    let head = String::from_utf8_lossy(&raw[..at]).to_ascii_lowercase();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (status, head, raw[at + 4..].to_vec())
}

/// A picture a tool read is a blob: the fence names its id, and `…/blobs/{id}` answers it with one
/// Range, an ETag that is the id and an immutable cache. Another id is not this session's, a token
/// narrowed without `media:read` is refused, and an upload is stored but not readable until a row
/// names it.
#[test]
fn a_blob_the_session_names_is_streamed_with_range_etag_and_cache() {
    let _env = lock_env();
    let png = letibot_transcript::testing::png(8, 8);
    let world = World::start(
        "blobroute",
        vec![
            Script::ToolCall {
                id: "call_read_pic".into(),
                name: "read".into(),
                arguments: json!({"path": "shot.png"}),
            },
            Script::Text("done-marker".into()),
        ],
    );
    std::fs::write(world.worktree.join("shot.png"), &png).expect("write the picture");
    expose(&world);
    const NARROW: &str = "tok-narrow-not-a-real-one";
    let addr = start_server_tokens(
        &world,
        None,
        None,
        None,
        &format!(
            "alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\nreader {NARROW} owner scope=sessions:read\n"
        ),
    );
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "what is in shot.png");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));
    let fences = fence_jsons(&content, "media");
    let item = &fences[0]["items"][0];
    let id = item["blob"]
        .as_str()
        .expect("the picture is a blob")
        .to_string();
    assert_eq!(id, letibot_blob::id_of(&png));
    assert_eq!(item["available"], true, "{item}");

    let route = format!("/v1/sessions/{model}/blobs/{id}");
    let (status, head, got) = raw_call(addr, "GET", &route, TOKEN_A, &[], b"");
    assert_eq!(status, 200, "{head}");
    assert_eq!(got, png);
    for line in [
        "content-type: image/png".to_string(),
        format!("etag: \"{id}\""),
        "cache-control: private, max-age=31536000, immutable".into(),
        "accept-ranges: bytes".into(),
        format!("content-length: {}", png.len()),
    ] {
        assert!(head.contains(&line), "{line} missing: {head}");
    }

    let (status, head, got) =
        raw_call(addr, "GET", &route, TOKEN_A, &[("Range", "bytes=0-7")], b"");
    assert_eq!(status, 206, "{head}");
    assert_eq!(got, &png[..8]);
    assert!(
        head.contains(&format!("content-range: bytes 0-7/{}", png.len())),
        "{head}"
    );
    let (status, head, got) = raw_call(addr, "GET", &route, TOKEN_A, &[("Range", "bytes=-4")], b"");
    assert_eq!(status, 206, "{head}");
    assert_eq!(got, &png[png.len() - 4..]);

    let (status, head, got) = raw_call(
        addr,
        "GET",
        &route,
        TOKEN_A,
        &[("Range", "bytes=99999-")],
        b"",
    );
    assert_eq!(status, 416, "{head}");
    assert!(got.is_empty());
    assert!(
        head.contains(&format!("content-range: bytes */{}", png.len())),
        "{head}"
    );

    let (status, head, got) = raw_call(addr, "HEAD", &route, TOKEN_A, &[], b"");
    assert_eq!(status, 200, "{head}");
    assert!(got.is_empty(), "a HEAD carries no body");
    assert!(
        head.contains(&format!("content-length: {}", png.len())),
        "{head}"
    );

    let etag = format!("\"{id}\"");
    let (status, _, got) = raw_call(
        addr,
        "GET",
        &route,
        TOKEN_A,
        &[("If-None-Match", &etag)],
        b"",
    );
    assert_eq!(status, 304);
    assert!(got.is_empty());

    // The old media route answers the same bytes from the store.
    let media = format!("/v1/sessions/{model}/media/{}", media_id(&fences[0], 0));
    let (status, head, got) =
        raw_call(addr, "GET", &media, TOKEN_A, &[("Range", "bytes=1-2")], b"");
    assert_eq!(status, 206, "{head}");
    assert_eq!(got, &png[1..3]);

    // Another session's bytes, or bytes nobody named, are not here.
    let other = format!("/v1/sessions/{model}/blobs/{}", "f".repeat(64));
    let (status, body) = call(addr, "GET", &other, Some(TOKEN_A), None);
    assert_eq!(status, 404, "{body}");
    assert_golden("blobs-404-not-named.json", &reply(status, &body));
    let (status, body) = call(addr, "GET", &route, Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("not_owner"), "{body}");
    let (status, body) = call(addr, "GET", &route, Some(NARROW), None);
    assert_eq!(status, 403, "{body}");
    assert_golden("blobs-403-insufficient-scope.json", &reply(status, &body));
    let (status, body) = call(addr, "GET", &media, Some(NARROW), None);
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("insufficient_scope"), "{body}");

    // An upload is stored and answered by id; no row names it yet, so it is not readable.
    let (status, _, body) = raw_call(
        addr,
        "POST",
        &format!("/v1/sessions/{model}/blobs"),
        TOKEN_A,
        &[("Content-Type", "image/png"), ("X-Filename", "up.png")],
        &letibot_transcript::testing::png(2, 2),
    );
    let body = String::from_utf8(body).unwrap();
    assert_eq!(status, 201, "{body}");
    let up: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(up["mime"], "image/png", "{up}");
    assert_eq!(up["kind"], "image", "{up}");
    assert_golden("blobs-upload-201.json", &reply(status, &body));
    let (status, _) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/blobs/{}", up["id"].as_str().unwrap()),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "an upload no row names is not readable");
}

/// A file a tool wrote that a chat can look at — a model, a clip — is an item of the kind its
/// name says, and the route streams the file out of the session's own workspace. A file that
/// outgrew the cap is a 413 that names it, and says nothing about the clip beside it.
#[test]
fn a_model_and_a_video_a_tool_wrote_are_items_of_their_kind_and_the_route_streams_their_files() {
    let _env = lock_env();
    let mp4 = "ftypisom a clip a test wrote\n";
    let world = World::start_with_rules(
        "mediamodel",
        vec![
            Script::ToolCall {
                id: "call_write_stl".into(),
                name: "write".into(),
                arguments: json!({"path": "cube.stl", "content": CUBE_STL}),
            },
            Script::ToolCall {
                id: "call_write_mp4".into(),
                name: "write".into(),
                arguments: json!({"path": "clip.mp4", "content": mp4}),
            },
            Script::Text("done-marker".into()),
        ],
        write_allowed(),
    );
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "model a tetrahedron and film it");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));

    let fences = fence_jsons(&content, "media");
    assert_eq!(
        fences.len(),
        2,
        "one fence per call that named a file: {content}"
    );
    let stl = &fences[0];
    assert_eq!(stl["call_id"], "call_write_stl", "{stl}");
    assert_eq!(stl["items"][0]["kind"], "model", "{stl}");
    assert_eq!(stl["items"][0]["mime"], "model/stl", "{stl}");
    assert_eq!(stl["items"][0]["name"], "cube.stl", "{stl}");
    assert_eq!(stl["items"][0]["bytes"], CUBE_STL.len() as u64, "{stl}");
    assert!(
        stl["items"][0].get("width").is_none(),
        "a model has no pixels to claim: {stl}"
    );
    let video = &fences[1];
    assert_eq!(video["call_id"], "call_write_mp4", "{video}");
    assert_eq!(video["items"][0]["kind"], "video", "{video}");
    assert_eq!(video["items"][0]["mime"], "video/mp4", "{video}");
    assert_eq!(video["items"][0]["name"], "clip.mp4", "{video}");
    // Each fence follows its own call's tool fence, and the two come in call order.
    let stl_tool = content
        .find("\"id\":\"call_write_stl\"")
        .expect("the stl tool fence");
    let stl_media = content
        .find("\"call_id\":\"call_write_stl\"")
        .expect("the stl media fence");
    let mp4_tool = content
        .find("\"id\":\"call_write_mp4\"")
        .expect("the mp4 tool fence");
    let mp4_media = content
        .find("\"call_id\":\"call_write_mp4\"")
        .expect("the mp4 media fence");
    assert!(
        stl_tool < stl_media && stl_media < mp4_tool && mp4_tool < mp4_media,
        "{content}"
    );
    assert_golden(
        "completion-tool-media-file.sse",
        &normalise(&body, &volatile(&world)),
    );

    let stl_route = format!("/v1/sessions/{model}/media/{}", media_id(stl, 0));
    let (status, head, got) = get_bytes(addr, &stl_route, TOKEN_A);
    assert_eq!(status, 200, "{head}");
    assert!(head.contains("content-type: model/stl"), "{head}");
    assert_eq!(got, CUBE_STL.as_bytes());
    let mp4_route = format!("/v1/sessions/{model}/media/{}", media_id(video, 0));
    let (status, head, got) = get_bytes(addr, &mp4_route, TOKEN_A);
    assert_eq!(status, 200, "{head}");
    assert!(head.contains("content-type: video/mp4"), "{head}");
    assert_eq!(got, mp4.as_bytes());

    // The cap is on the file as it is when the route is asked, not as the fence measured it.
    std::fs::File::options()
        .write(true)
        .open(world.worktree.join("cube.stl"))
        .and_then(|f| f.set_len(64 * 1024 * 1024 + 1))
        .expect("grow the stl past the cap");
    let (status, body) = call(addr, "GET", &stl_route, Some(TOKEN_A), None);
    assert_eq!(status, 413, "{body}");
    assert!(body.contains("too_large"), "{body}");
    assert_golden("media-413-too-large.json", &reply(status, &body));
    let (status, _, got) = get_bytes(addr, &mp4_route, TOKEN_A);
    assert_eq!(status, 200);
    assert_eq!(
        got,
        mp4.as_bytes(),
        "one file over the cap says nothing about another"
    );
}

/// The workspace is the boundary the route holds: a call that named a file outside it gets an
/// item in the fence — that is what the tool really touched — and no bytes from the route.
#[test]
fn a_media_file_outside_the_sessions_workspace_is_named_but_never_streamed() {
    let _env = lock_env();
    let world = World::start("moutside", vec![]);
    // A sibling of the worktree, so the session's own root does not contain it.
    let outside = world.dir.path().join("outside.stl");
    std::fs::write(&outside, CUBE_STL).expect("write the file outside the workspace");
    world.fake.push(Script::ToolCall {
        id: "call_read_outside".into(),
        name: "read".into(),
        arguments: json!({"path": outside.to_string_lossy()}),
    });
    world.fake.push(Script::Text("done-marker".into()));
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "read the stl next to my workspace");
    assert_eq!(status, 200, "{body}");
    let content = streamed_content(&sse_chunks(&body));

    let fences = fence_jsons(&content, "media");
    assert_eq!(fences.len(), 1, "the call named a media file: {content}");
    assert_eq!(fences[0]["items"][0]["kind"], "model", "{:?}", fences[0]);
    assert_eq!(
        fences[0]["items"][0]["name"], "outside.stl",
        "{:?}",
        fences[0]
    );
    let route = format!("/v1/sessions/{model}/media/{}", media_id(&fences[0], 0));
    let (status, body) = call(addr, "GET", &route, Some(TOKEN_A), None);
    assert_eq!(status, 403, "{body}");
    assert!(body.contains("outside_workspace"), "{body}");
    assert_golden("media-403-outside.json", &reply(status, &body));
}

// ---------------------------------------------------------------------------
// A session's model and mode, switched from the chat
// ---------------------------------------------------------------------------

/// A model the world's `glm` door serves and no list names by default: the daemon takes any model
/// of a door this box holds a key for.
const SWITCHED: &str = "glm/glm-switched";

/// A door whose window cannot hold a conversation: the daemon refuses the move onto it with both
/// numbers, and the route has to carry them to the chat as `window_too_small`.
const NARROW_PROVIDERS: &str = "\n[provider.narrow]\nprotocol = \"chat-completions\"\nmodel = \"narrow-model\"\nkey = \"sk-test\"\nurl = \"{url}\"\nwindow = 2048\n";
const NARROW: &str = "narrow/narrow-model";

/// The routes under `/v1/sessions/{model}/…`, addressed by the session id: `verb` is taken as it
/// comes, so no test spells a title's percent-encoding.
fn under(world: &World, verb: &str) -> String {
    format!("{}/{}/{}", head_api::PATH_SESSIONS, world.session, verb)
}

/// The model the daemon says answers this session now, read back through the route.
fn current_said(addr: SocketAddr, world: &World) -> String {
    let (_, body) = call(addr, "GET", &under(world, "models"), Some(TOKEN_A), None);
    serde_json::from_str::<Value>(&body).unwrap_or_else(|e| panic!("{e}: {body}"))["current"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The session's `mode` row as the daemon serves it, through a probe that can decide nothing.
fn mode_row_of(socket: &Path, session: &str) -> String {
    let (mut client, _hello, reader) = HeadClient::attach(
        socket,
        session,
        0,
        "remote",
        "probe:mode",
        Caps {
            can_decide: false,
            ..Caps::default()
        },
    )
    .expect("a probe attaches");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));
    client.settings().expect("the rows are asked for");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(!left.is_zero(), "the daemon never answered the rows");
        if let Ok(Inbound::Frame(ServerFrame::Settings { rows })) = rx.recv_timeout(left)
            && let Some(row) = rows.iter().find(|r| r.key == "mode")
        {
            let _ = client.detach();
            return row.value.clone();
        }
    }
}

/// A person at a terminal - the `tui` kind, deciding - the only head the daemon puts a mode
/// confirmation in front of. A pump thread keeps its frames; the test reads them.
struct Person {
    client: Mutex<HeadClient>,
    frames: Mutex<mpsc::Receiver<Inbound>>,
}

impl Person {
    fn attach(socket: &Path, session: &str) -> Person {
        let (client, hello, reader) =
            HeadClient::attach(socket, session, 0, "tui", "dead@lab1x2", Caps::default())
                .expect("a person's head attaches");
        assert!(matches!(hello, ServerFrame::Hello { .. }), "{hello:?}");
        let (tx, frames) = mpsc::channel();
        std::thread::spawn(move || pump(reader, tx));
        Person {
            client: Mutex::new(client),
            frames: Mutex::new(frames),
        }
    }

    /// The confirmation card this head was shown: its id and the point it is about.
    fn the_card(&self, within: Duration) -> (String, String) {
        let deadline = std::time::Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "no confirmation card within {within:?}");
            match self.frames.lock().unwrap().recv_timeout(left) {
                Ok(Inbound::Frame(ServerFrame::ModeConfirm { req_id, name, .. })) => {
                    return (req_id, name);
                }
                Ok(_) => continue,
                Err(e) => panic!("the person's head heard nothing more: {e}"),
            }
        }
    }

    fn consent(&self, req_id: &str, yes: bool) {
        self.client
            .lock()
            .unwrap()
            .mode_consent(0, req_id, yes)
            .expect("the answer goes out on the person's own socket");
    }
}

/// `GET /v1/sessions/{model}/models` is the TUI's model picker - the daemon's `model` row
/// with the facts beside it, read over the same `Settings` frame - as the rows this box can take.
/// The list itself is not pinned as a golden: which doors a box holds keys for, and how many
/// models the catalogue behind them names, are facts of the machine, not of this contract.
#[test]
fn the_models_route_lists_the_rows_the_picker_offers() {
    let _env = lock_env();
    let world = World::start("models", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let path = under(&world, "models");

    let (status, body) = call(addr, "GET", &path, Some(TOKEN_B), None);
    assert_eq!(status, 403, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "not_owner"
    );

    let (status, body) = call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let current = v["current"].as_str().expect("`current` is a string");
    assert!(current.starts_with("glm/"), "{body}");
    let rows = v["models"].as_array().expect("`models` is a list");
    // `local` is listed only when its server answers, so it is checked only when it is there.
    if let Some(local) = rows.iter().find(|r| r["id"] == "local") {
        assert_eq!(
            local["hosting"], "self",
            "the daemon's own server needs no key: {body}"
        );
    }
    let now = rows
        .iter()
        .find(|r| r["id"] == current)
        .expect("the current model is a row");
    assert_eq!(now["hosting"], "cloud", "{body}");
    assert_eq!(now["label"], current, "{now}");
    let marked: Vec<&Value> = rows.iter().filter(|r| r["current"] == true).collect();
    assert_eq!(
        marked.len(),
        1,
        "exactly one row is what answers now: {body}"
    );
    assert_eq!(marked[0]["id"], current, "{body}");
    for row in rows {
        assert!(row["label"].is_string(), "every row is labelled: {row}");
        assert!(
            row["window"].is_number() || row["window"].is_null(),
            "a window is the catalogue's count or its silence: {row}"
        );
        assert!(
            row["hosting"] == "self" || row["hosting"] == "cloud",
            "a row says whether a key is held for it: {row}"
        );
        assert!(
            row["available"].is_boolean(),
            "a row says whether it answers: {row}"
        );
    }
}

/// `POST /v1/sessions/{model}/model` - a door this box cannot take is `unknown_model`, and a
/// switch on an idle session stands now: the row says so when it is read back.
#[test]
fn the_model_route_switches_the_session_and_refuses_an_unknown_model() {
    let _env = lock_env();
    let world = World::start("switch", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let v = volatile(&world);

    let (status, body) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({"llm": "nope/not-a-model", "when": "now"}).to_string()),
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "unknown_model"
    );
    assert_golden("model-400.json", &normalise(&reply(status, &body), &v));

    let (status, body) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({"llm": SWITCHED, "when": "turn_end"}).to_string()),
    );
    assert_eq!(status, 200, "{body}");
    let said: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(said["current"], SWITCHED, "{body}");
    assert_eq!(
        said["applies"], "now",
        "nothing runs, so the moment is the next request: {body}"
    );
    assert_golden("model-200.json", &normalise(&reply(status, &body), &v));

    let (status, body) = call(addr, "GET", &under(&world, "models"), Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["current"],
        SWITCHED,
        "{body}"
    );
}

/// A `when` that names no moment, and a body that names no model, are the chat's mistakes:
/// 400, and nothing is sent to the daemon.
#[test]
fn a_model_switch_names_its_model_and_its_moment() {
    let _env = lock_env();
    let world = World::start("badwhen", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let before = current_said(addr, &world);

    let (status, said) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({"llm": SWITCHED, "when": "someday"}).to_string()),
    );
    assert_eq!(status, 400, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&said).unwrap()["error"]["code"],
        "bad_when",
        "{said}"
    );

    let (status, said) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({ "when": "now" }).to_string()),
    );
    assert_eq!(status, 400, "{said}");
    assert_eq!(
        serde_json::from_str::<Value>(&said).unwrap()["error"]["code"],
        "unknown_model",
        "{said}"
    );
    assert_eq!(current_said(addr, &world), before, "nothing moved");
    assert!(
        world.fake.requests().is_empty(),
        "a refused switch asked the door something: {:?}",
        world.fake.requests()
    );
}

/// Asked while a turn runs, `turn_end` waits for it - the turn finishes on the model it
/// started on - and the row moves when the turn ends.
#[test]
fn a_turn_end_switch_waits_for_the_turn() {
    let _env = lock_env();
    let gate = Gate::new();
    let world = World::start(
        "turnend",
        vec![Script::HoldAfterFirst {
            first: "held".into(),
            rest: Vec::new(),
            gate: gate.clone(),
        }],
    );
    expose(&world);
    let addr = start_server(&world);
    let before = current_said(addr, &world);
    let body = json!({
        "model": world.session,
        "stream": true,
        "messages": [{"role": "user", "content": "hold this"}],
    })
    .to_string();
    let mut s = request(addr, "POST", PATH_CHAT, Some(TOKEN_A), Some(&body));
    let first = read_until(&mut s, "held");
    assert!(first.contains("held"), "{first}");

    let (status, said) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({"llm": SWITCHED, "when": "turn_end"}).to_string()),
    );
    assert_eq!(status, 200, "{said}");
    let said: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(said["applies"], "turn_end", "{said}");
    assert_eq!(said["current"], before, "{said}");
    assert_ne!(
        said["current"], SWITCHED,
        "the turn in flight is still on the model it started on: {said}"
    );

    gate.release();
    let _ = read_all(s);
    wait_until("the switch lands when the turn ends", || {
        current_said(addr, &world) == SWITCHED
    });
}

/// `on_compaction` is the fourth moment and the daemon keeps it as one: the session does not
/// move now, and the answer says a fold is what it waits for.
#[test]
fn an_on_compaction_switch_waits_for_a_fold() {
    let _env = lock_env();
    let world = World::start("onfold", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let before = current_said(addr, &world);

    let (status, said) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({"llm": SWITCHED, "when": "on_compaction"}).to_string()),
    );
    assert_eq!(status, 200, "{said}");
    let v: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(v["applies"], "on_compaction", "{said}");
    assert_eq!(v["current"], before, "a fold has not come: {said}");
}

/// A door whose window cannot hold the conversation is refused by the daemon with both
/// numbers, and the route carries them as `window_too_small` so a chip can say the counts.
#[test]
fn a_switch_onto_a_door_too_small_for_the_conversation_says_both_numbers() {
    let _env = lock_env();
    let world = World::start_with_providers(
        "toosmall",
        vec![Script::Text("unused".into())],
        NARROW_PROVIDERS,
    );
    expose(&world);
    let addr = start_server(&world);
    let before = current_said(addr, &world);

    let (status, said) = call(
        addr,
        "POST",
        &under(&world, "model"),
        Some(TOKEN_A),
        Some(&json!({"llm": NARROW, "when": "now"}).to_string()),
    );
    assert_eq!(status, 409, "{said}");
    let v: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(v["error"]["code"], "window_too_small", "{said}");
    let window = v["error"]["window"].as_u64().expect("`window` is a count");
    let resident = v["error"]["resident"]
        .as_u64()
        .expect("`resident` is a count");
    assert_eq!(window, 2048, "the door's own window: {said}");
    assert!(resident > window, "and the conversation over it: {said}");
    assert_eq!(
        current_said(addr, &world),
        before,
        "a refused switch moved nothing"
    );
}

/// `POST /v1/sessions/{model}/mode` moves a point the session offers, in the spellings the
/// daemon's own parser takes, and answers with the point as the daemon spells it.
#[test]
fn the_mode_route_moves_a_mode_and_refuses_a_point_that_is_not_offered() {
    let _env = lock_env();
    let world = World::start("mode", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let post = |mode: &str| {
        let (status, raw) = call(
            addr,
            "POST",
            &under(&world, "mode"),
            Some(TOKEN_A),
            Some(&json!({ "mode": mode }).to_string()),
        );
        let said = serde_json::from_str::<Value>(&raw).unwrap_or_else(|e| panic!("{e}: {raw}"));
        (status, said, raw)
    };

    let (status, said, _) = post("no-such-point");
    assert_eq!(status, 400, "{said}");
    assert_eq!(said["error"]["code"], "unknown_mode", "{said}");

    let (status, said, _) = post("");
    assert_eq!(status, 400, "{said}");
    assert_eq!(said["error"]["code"], "unknown_mode", "{said}");

    // `default` is the point the daemon calls `always-ask`, and `writes-allowed` the one it spells
    // with a space: the chat's words are the daemon's parser's words, and the answer is the row's.
    let (status, said, _) = post("default");
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["mode"], "always-ask", "{said}");
    assert_eq!(
        mode_row_of(&world.socket, &world.session),
        "always-ask",
        "the daemon's row moved"
    );

    let (status, said, raw) = post("writes-allowed");
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["mode"], "writes allowed", "{said}");
    assert_eq!(
        mode_row_of(&world.socket, &world.session),
        "writes allowed",
        "the daemon's row moved"
    );
    assert_golden(
        "mode-200.json",
        &normalise(&reply(status, &raw), &volatile(&world)),
    );
}

/// `allow-all` is a person's answer, so it is ASKED: the daemon puts the card in front of a
/// terminal's head only, the dock lists it from head-api's own record as the session's own `mode`
/// card, and an answer sent from the dock is refused by the daemon - a `remote` head cannot consent
/// - in the words saying so.
#[test]
fn the_mode_route_asks_for_allow_all_as_a_card_a_person_answers() {
    let _env = lock_env();
    let world = World::start("modeask", vec![Script::Text("unused".into())]);
    expose(&world);
    let addr = start_server(&world);
    let v = volatile(&world);
    // The point the world starts at is the one that must still stand after a refused ask and an
    // unanswered one: the assertion is that nothing moved, not which point a box defaults to.
    let start = mode_row_of(&world.socket, &world.session);
    let post = |mode: &str| {
        let (status, raw) = call(
            addr,
            "POST",
            &under(&world, "mode"),
            Some(TOKEN_A),
            Some(&json!({ "mode": mode }).to_string()),
        );
        let said = serde_json::from_str::<Value>(&raw).unwrap_or_else(|e| panic!("{e}: {raw}"));
        (status, said, raw)
    };

    // Nobody at a terminal: the daemon has no head to put the card in front of, and says so.
    let (status, said, _) = post("allow-all");
    assert_eq!(status, 409, "{said}");
    assert_eq!(said["error"]["code"], "refused", "{said}");
    assert!(
        said["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no head to confirm on"),
        "{said}"
    );
    assert_eq!(
        mode_row_of(&world.socket, &world.session),
        start,
        "nothing moved"
    );

    let person = Person::attach(&world.socket, &world.session);
    let (status, said, raw) = post("allow-all");
    assert_eq!(status, 202, "{said}");
    let pending = said["pending_card"].as_str().expect("the card's id");
    assert_golden(
        "mode-202-consent.json",
        &normalise(&reply(status, &raw), &v),
    );
    let (card, asked) = person.the_card(Duration::from_secs(20));
    assert_eq!(
        card, pending,
        "the id is the one the terminal's head was shown"
    );
    assert_eq!(asked, "allow-all");
    assert_eq!(
        mode_row_of(&world.socket, &world.session),
        start,
        "asked, not switched"
    );

    let (status, listed) = cards_of(addr, &world.session);
    assert_eq!(status, 200, "{listed}");
    let card = listed["cards"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|c| c["req_id"] == pending)
        .expect("the dock lists the confirmation as this session's own");
    assert_eq!(card["kind"], "mode", "{card}");
    assert_eq!(card["owner"], "session", "{card}");
    assert_eq!(card["choices"].as_array().unwrap().len(), 2, "{card}");

    // The dock's answer is a program's, and the daemon refuses it: the card stays open.
    let (status, answered) = answer_card(addr, &world.session, pending, json!({"choice": 1}));
    assert_eq!(status, 409, "{answered}");
    assert!(
        !answered["error"].as_str().unwrap_or("").is_empty(),
        "{answered}"
    );
    let (_, listed) = cards_of(addr, &world.session);
    assert!(
        listed["cards"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["req_id"] == pending),
        "a refused answer took the card down: {listed}"
    );

    person.consent(pending, true);
    wait_until(
        "the confirmation leaves the dock once the person answered",
        || {
            let (_, listed) = cards_of(addr, &world.session);
            !listed["cards"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["req_id"] == pending)
        },
    );
    let row = mode_row_of(&world.socket, &world.session);
    assert!(
        row.starts_with("allow-all"),
        "the consented point is in force: {row}"
    );
}

/// S13: the shape of one stored entry, pointing at the diagram by its source digest the way a
/// chat names it.
fn selection_entry(container: Value) -> Value {
    json!({
        "ref": {"type": "mermaid", "container": container, "version": 1, "path": "node/A"},
        "kind": "node",
        "label": "A",
    })
}

/// S13: a selection made through head-api reaches a TUI head of the session at once, and one the
/// TUI makes reaches the chat through the notify push; a write at a rev the daemon has moved past
/// is 409 with what is stored, a digest nobody drew is 422, and a clear keeps the rev growing.
#[test]
fn a_selection_made_in_one_head_is_the_others() {
    let _env = lock_env();
    const DIAGRAM: &str = "flowchart LR\n  A --> B";
    let world = World::start(
        "select",
        vec![Script::Text(format!(
            "Drawn:\n\n```mermaid\n{DIAGRAM}\n```\n"
        ))],
    );
    expose(&world);
    let stub = NotifyStub::start();
    let addr = start_server_notifying(&world, &stub, &format!("alice {TOKEN_A} owner\n"), "sel");
    wait_until("the watch head attaches", || watch_attached(&world));
    let model = model_id(&world);
    let (status, _) = chat(addr, &model, "draw it");
    assert_eq!(status, 200);
    let store = Store::open(&world.store_path).expect("the store");
    wait_until("the diagram row is stored", || {
        store
            .current_transcript_id(&world.session)
            .ok()
            .flatten()
            .and_then(|t| store.fenced_rows(&t, "assistant", 5).ok())
            .is_some_and(|r| !r.is_empty())
    });
    let path = format!("/v1/sessions/{model}/selection");

    let (mut tui, _hello, reader) = HeadClient::attach(
        &world.socket,
        &world.session,
        0,
        "tui",
        "dead",
        Caps::default(),
    )
    .expect("tui attach");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || pump(reader, tx));
    let tui_sees = |rev: u64| loop {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Inbound::Frame(ServerFrame::Selection {
                rev: r,
                selection,
                by,
                ..
            })) if r == rev => return (selection, by),
            Ok(_) => continue,
            Err(e) => panic!("the TUI head never saw rev {rev}: {e}"),
        }
    };

    let (status, v) = json_call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v,
        json!({"v": 1, "rev": 0, "entries": [], "attached": false})
    );

    let fence = head_api::selection_fence_digest(DIAGRAM);
    let body = json!({"entries": [selection_entry(json!({"fence": fence}))]}).to_string();
    let (status, v) = json_call(addr, "PUT", &path, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["rev"], 1, "{v}");
    let container = &v["entries"][0]["ref"]["container"];
    assert_eq!(container["fence"], fence.as_str(), "{v}");
    assert_eq!(
        (container["part"].clone(), container["block"].clone()),
        (json!(0), json!(0))
    );
    let item = container["message"]
        .as_str()
        .expect("an item id")
        .to_string();
    assert!(
        assistant_said(&world, "Drawn"),
        "the container names the row that drew it"
    );
    let mut pinned = v.clone();
    pinned["entries"][0]["ref"]["container"]["message"] = json!("<item>");
    assert_golden("selection-200.json", &pretty(&pinned.to_string()));

    let (stored, by) = tui_sees(1);
    assert_eq!(by, "librechat:alice");
    let stored: Value = serde_json::from_str(&stored.expect("a selection")).unwrap();
    assert_eq!(
        stored["entries"][0]["ref"]["container"],
        json!({"message": item, "part": 0, "block": 0}),
        "the daemon keeps the TUI's container, never the digest"
    );

    let stale = json!({"rev": 0, "entries": []}).to_string();
    let (status, v) = json_call(addr, "PUT", &path, Some(TOKEN_A), Some(&stale));
    assert_eq!(status, 409, "{v}");
    assert_eq!(
        (v["error"].clone(), v["rev"].clone()),
        (json!("stale_rev"), json!(1))
    );
    assert_eq!(v["entries"].as_array().map(Vec::len), Some(1), "{v}");

    // The TUI attaches it; the chat hears of it by the push, and reads it back with the digest.
    let mut attached = stored.clone();
    attached["attached"] = json!(true);
    tui.set_selection(None, Some(1), Some(attached.to_string()))
        .expect("the frame")
        .expect("a current daemon");
    tui_sees(2);
    wait_until("a selection push", || {
        stub.seen().iter().any(|c| c.body["type"] == "selection")
    });
    let pushes: Vec<Value> = stub
        .seen()
        .into_iter()
        .map(|c| c.body)
        .filter(|b| b["type"] == "selection")
        .collect();
    assert_eq!(
        pushes.len(),
        1,
        "alice's own write is not pushed back: {pushes:?}"
    );
    assert_eq!(pushes[0]["rev"], 2);
    assert_eq!(pushes[0]["by"], "dead");
    assert_eq!(pushes[0]["label"], "alice");
    assert_eq!(pushes[0]["session_id"], world.session.as_str());
    let (status, v) = json_call(addr, "GET", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        (v["rev"].clone(), v["attached"].clone()),
        (json!(2), json!(true))
    );
    assert_eq!(v["entries"][0]["ref"]["container"]["fence"], fence.as_str());

    // A chat's write that names no `attached` keeps the TUI's.
    let (status, v) = json_call(addr, "PUT", &path, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        (v["rev"].clone(), v["attached"].clone()),
        (json!(3), json!(true))
    );

    let unknown = json!({"entries": [selection_entry(json!({"fence": "0".repeat(64)}))]});
    let (status, v) = json_call(
        addr,
        "PUT",
        &path,
        Some(TOKEN_A),
        Some(&unknown.to_string()),
    );
    assert_eq!(status, 422, "{v}");
    assert_eq!(v["error"], "unknown_fence");

    let (status, v) = json_call(addr, "DELETE", &path, Some(TOKEN_A), None);
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v,
        json!({"v": 1, "rev": 4, "entries": [], "attached": false})
    );
    tui_sees(4);
    let _ = tui.detach();
}

/// S13: the route is the owner's, like every route under `/v1/sessions/`.
#[test]
fn the_selection_is_the_owners() {
    let _env = lock_env();
    let world = World::start("select-owner", vec![Script::Text("ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let model = model_id(&world);
    let (status, _) = call(
        addr,
        "GET",
        &format!("/v1/sessions/{model}/selection"),
        Some(TOKEN_B),
        None,
    );
    assert_eq!(status, 403);
    let (status, v) = json_call(
        addr,
        "PUT",
        &format!("/v1/sessions/{model}/selection"),
        Some(TOKEN_A),
        Some("{\"entries\": 3}"),
    );
    assert_eq!(status, 400, "{v}");
}

// ──────────────────────── Pins, reactions, search, and rows filed from a line ────────────────────────

/// A line can be pinned and reacted to through the API, both read back on the line and in the
/// strip, both taken off again; search finds it; a mark on a line the room does not hold is 404.
#[test]
fn a_line_is_pinned_reacted_to_and_found() {
    let _env = lock_env();
    let world = World::start("marks", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("marks");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let seq = seat_says(&writer, "host", "the gate is green on lab");
    let post = |path: &str, body: Value| {
        let (status, body) = call(addr, "POST", path, Some(TOKEN_A), Some(&body.to_string()));
        (
            status,
            serde_json::from_str::<Value>(&body).unwrap_or(Value::Null),
        )
    };

    let (status, v) = post("/v1/rooms/host/pins", json!({ "seq": seq }));
    assert_eq!((status, v["pinned"].clone()), (200, json!(true)), "{v}");
    let (status, body) = call(addr, "GET", "/v1/rooms/host/pins", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let pins: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(pins["pins"][0]["seq"], seq, "{body}");
    assert_eq!(pins["pins"][0]["by"], "operator", "{body}");
    assert_eq!(
        pins["pins"][0]["text"], "the gate is green on lab",
        "{body}"
    );

    let (status, v) = post(
        "/v1/rooms/host/reactions",
        json!({ "seq": seq, "emoji": "+1" }),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["reactions"],
        json!([{ "emoji": "+1", "count": 1, "by": ["operator"], "mine": true }]),
        "{v}"
    );
    let (status, body) = call(addr, "GET", "/v1/rooms/host/messages", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let read: Value = serde_json::from_str(&body).unwrap();
    let line = &read["messages"][0];
    assert_eq!(line["pinned"]["by"], "operator", "{body}");
    assert_eq!(line["reactions"][0]["emoji"], "+1", "{body}");

    let (status, v) = post(
        "/v1/rooms/host/reactions",
        json!({ "seq": seq, "emoji": "two words" }),
    );
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (400, json!("bad_emoji")),
        "{v}"
    );
    let (status, v) = post("/v1/rooms/host/pins", json!({ "seq": 999 }));
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (404, json!("no_message")),
        "{v}"
    );
    let (status, v) = post("/v1/rooms/host/pins", json!({}));
    assert_eq!(status, 400, "{v}");

    let (status, v) = post("/v1/rooms/host/pins", json!({ "seq": seq, "on": false }));
    assert_eq!((status, v["pinned"].clone()), (200, json!(false)), "{v}");
    let (_, v) = post(
        "/v1/rooms/host/reactions",
        json!({ "seq": seq, "emoji": "+1", "on": false }),
    );
    assert_eq!(v["reactions"], json!([]), "{v}");
    let (_, body) = call(addr, "GET", "/v1/rooms/host/pins", Some(TOKEN_A), None);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["pins"],
        json!([])
    );

    let (status, body) = call(
        addr,
        "GET",
        "/v1/rooms/host/search?q=GREEN",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let found: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(found["messages"][0]["seq"], seq, "{body}");
    let (status, _) = call(addr, "GET", "/v1/rooms/host/search?q=", Some(TOKEN_A), None);
    assert_eq!(status, 400);
    let (status, _) = call(addr, "GET", "/v1/rooms/host/pins", Some(TOKEN_B), None);
    assert_eq!(status, 403, "owner-only");
    drop(writer);
}

/// A row filed from a room line lands in the Claude Code seat's filed folder under the line's
/// name, and a thread reply on that line names the row; a row the board holds is 409.
#[test]
fn a_row_filed_from_a_line_links_both_ways() {
    let _env = lock_env();
    let world = World::start("filed", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("filed");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let _cc = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    Store::open(&world.store_path)
        .expect("the store")
        .put_seat_todos(
            SEAT,
            &[board_row(
                "review the routes",
                TodoStatus::Pending,
                TodoBy::Model,
            )],
        )
        .expect("the seat's board");
    let writer = seat(&room.socket(), "s-writer");
    let seq = seat_says(&writer, "host", "the gate went red on the leak guard");
    let route = format!("/v1/seats/{SEAT}/todos");

    let body = json!({ "content": "rerun  the gate", "room": "host", "seq": seq }).to_string();
    let (status, answer) = call(addr, "POST", &route, Some(TOKEN_A), Some(&body));
    assert_eq!(status, 201, "{answer}");
    let v: Value = serde_json::from_str(&answer).unwrap();
    let filed = format!("rerun the gate (from host#{seq})");
    assert_eq!(v["content"], filed, "{answer}");
    assert_eq!(v["seat"], SEAT, "{answer}");
    let line_seq = v["line_seq"].as_u64().expect("the thread reply");

    let dir = letibot_bridge::seat::filed_dir(&world.store_path, SEAT);
    let files: Vec<_> = std::fs::read_dir(&dir)
        .expect("the filed folder")
        .flatten()
        .collect();
    assert_eq!(files.len(), 1, "one row, one file");
    let row: Value = serde_json::from_slice(&std::fs::read(files[0].path()).unwrap()).unwrap();
    assert_eq!(row["content"], filed);

    let (_, body) = call(addr, "GET", "/v1/rooms/host/messages", Some(TOKEN_A), None);
    let read: Value = serde_json::from_str(&body).unwrap();
    let reply_line = read["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"] == line_seq)
        .unwrap_or_else(|| panic!("the reply: {body}"))
        .clone();
    assert_eq!(reply_line["thread"], seq, "{body}");
    assert_eq!(
        reply_line["refs"],
        json!([{ "kind": "todo", "id": format!("{SEAT}#{filed}") }]),
        "{body}"
    );

    let dup = json!({ "content": "review the routes" }).to_string();
    let (status, answer) = call(addr, "POST", &route, Some(TOKEN_A), Some(&dup));
    assert_eq!(status, 409, "{answer}");
    let (status, _) = call(
        addr,
        "POST",
        &route,
        Some(TOKEN_A),
        Some(r#"{"content":" "}"#),
    );
    assert_eq!(status, 400);
    let (status, _) = call(
        addr,
        "POST",
        &route,
        Some(TOKEN_A),
        Some(r#"{"content":"x","room":"host"}"#),
    );
    assert_eq!(status, 400, "room without seq");
    let (status, _) = call(
        addr,
        "POST",
        "/v1/seats/nobody/todos",
        Some(TOKEN_A),
        Some(r#"{"content":"x"}"#),
    );
    assert_eq!(status, 404);
    let _ = std::fs::remove_dir_all(&dir);
    drop(writer);
}

// ─────────────────── the seat board's two write routes: an answer and a state ───────────────────

const ASK_ROW: &str = "deploy the staging box";
const ASK_QUESTION: &str = "which database should staging use?";

/// The row the model wrote and the operator has not answered, as `todo_write` leaves it.
fn asking_operator_row() -> TodoItem {
    TodoItem {
        needs: vec![TodoNeed::Operator {
            question: ASK_QUESTION.into(),
            options: vec!["postgres".into(), "sqlite".into()],
        }],
        ..board_row(ASK_ROW, TodoStatus::Pending, TodoBy::Model)
    }
}

/// The reply a stored board keeps for the row's question, `None` while it still waits.
fn stored_answer(rows: &[TodoItem], question: &str) -> Option<String> {
    rows.iter()
        .filter(|row| row.content.trim() == ASK_ROW)
        .flat_map(|row| row.needs.iter())
        .find_map(|need| match need {
            TodoNeed::Answered {
                question: q, reply, ..
            } if q == question => Some(reply.clone()),
            _ => None,
        })
}

fn still_asks(rows: &[TodoItem]) -> bool {
    rows.iter().any(|row| {
        row.content.trim() == ASK_ROW
            && row.needs.iter().any(
                |n| matches!(n, TodoNeed::Operator { question, .. } if question == ASK_QUESTION),
            )
    })
}

/// A session seat's question is answered by an explicit act on that row and never by chat text:
/// the act is the TUI's own `AnswerTodo` through the daemon, the model is told, the right row
/// carries the reply, a repeat is a no-op that answers the reply that stands, and the operator's
/// own row is completed through the same frame the TUI's pane sends while a model's row is not
/// theirs to move.
#[test]
fn a_session_seats_question_is_answered_by_the_act_and_never_by_chat_text() {
    let _env = lock_env();
    let world = World::start(
        "seatans",
        vec![
            Script::ToolCall {
                id: "call_plan".into(),
                name: "todo_write".into(),
                arguments: json!({
                    "todos": [{"content": ASK_ROW, "status": "pending",
                        "needs": [{"kind": "operator", "question": ASK_QUESTION,
                                   "options": ["postgres", "sqlite"]}]}]
                }),
            },
            Script::Text("planned".into()),
            Script::Text("a chat reply".into()),
            Script::Text("told the answer".into()),
        ],
    );
    expose(&world);
    let room = Coordinator::start("seatans");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let session_seat = letibot_room::SeatId::of_session("lab2x1", &world.session).to_string();
    let _session = seated(
        &room.socket(),
        &world.session,
        letibot_room::Seat::Session,
        &session_seat,
        "sess",
    );
    let model = model_id(&world);
    let (status, body) = chat(addr, &model, "plan the work");
    assert_eq!(status, 200, "{body}");
    wait_until("the model's row waits on the operator", || {
        still_asks(&board(&world))
    });
    let todos = format!("/v1/seats/{session_seat}/todos");
    let answer = format!("{todos}/answer");
    // The operator's own row, to move later.
    let (status, v) = json_call(
        addr,
        "POST",
        &todos,
        Some(TOKEN_A),
        Some(r#"{"content":"Pin the card dock"}"#),
    );
    assert_eq!(status, 201, "{v}");
    wait_until("the operator's row is on the board", || {
        board(&world)
            .iter()
            .any(|t| t.content == "Pin the card dock" && t.by == TodoBy::Operator)
    });

    // A chat message naming the answer answers nothing: the row still waits.
    let (status, body) = chat(addr, &model, "postgres");
    assert_eq!(status, 200, "{body}");
    wait_until("the chat's turn is answered", || {
        assistant_said(&world, "a chat reply")
    });
    assert!(
        still_asks(&board(&world)),
        "typed chat text answered a board row: {:?}",
        board(&world)
    );

    // An answer the question's options refuse, and a body that is not one answer, are refused
    // before anything is written - while the question is still open, which is when it matters.
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&json!({"content": ASK_ROW, "question": ASK_QUESTION, "choice": 3}).to_string()),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "invalid_answer", "{v}");
    for body in [
        json!({"content": ASK_ROW, "question": ASK_QUESTION}).to_string(),
        json!({"content": ASK_ROW, "question": ASK_QUESTION, "choice": 1, "text": "x"}).to_string(),
        json!({"question": ASK_QUESTION, "choice": 1}).to_string(),
    ] {
        let (status, v) = json_call(addr, "POST", &answer, Some(TOKEN_A), Some(&body));
        assert_eq!(status, 400, "{body}: {v}");
    }
    assert!(
        still_asks(&board(&world)),
        "a refused answer left the row waiting"
    );

    // The act: the row's words, the question, the choice - 1-based, as the cards route spells it.
    let said = json!({"content": ASK_ROW, "question": ASK_QUESTION, "choice": 1});
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&said.to_string()),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["answered"], true, "{v}");
    assert_eq!(v["already"], false, "{v}");
    assert_eq!(v["seat"], session_seat, "{v}");
    assert_eq!(v["content"], ASK_ROW, "{v}");
    assert_eq!(v["question"], ASK_QUESTION, "{v}");
    assert_eq!(v["reply"], "the operator chose \"postgres\"", "{v}");
    // The daemon told the model, as the TUI's answer does (the request body is JSON, so the
    // row's quotes are escaped: match the two halves, not the quoted whole).
    wait_until("the model is told the answer", || {
        world
            .fake
            .requests()
            .iter()
            .any(|r| r.contains("[answer] on") && r.contains("deploy the staging box"))
    });
    wait_until("the board carries the reply", || {
        stored_answer(&board(&world), ASK_QUESTION).is_some()
    });
    let (_, listed) = json_call(addr, "GET", &todos, Some(TOKEN_A), None);
    let row = listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["content"] == ASK_ROW)
        .expect("the row is listed");
    assert_eq!(row["needs"][0]["kind"], "answered", "{listed}");
    assert_eq!(
        row["needs"][0]["reply"], "the operator chose \"postgres\"",
        "{listed}"
    );

    // The repeat is the same act: answered, already, and the model is told nothing again.
    let before = world.fake.requests().len();
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&said.to_string()),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["answered"], true, "{v}");
    assert_eq!(v["already"], true, "{v}");
    assert_eq!(v["reply"], "the operator chose \"postgres\"", "{v}");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        world.fake.requests().len(),
        before,
        "a repeat tells the model nothing new"
    );

    // A question the row is not waiting on, and a row the board lacks, are named - after the
    // answer as before it, since neither depends on the row's state.
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(
            &json!({"content": ASK_ROW, "question": "a question nobody asked", "choice": 1})
                .to_string(),
        ),
    );
    assert_eq!(status, 409, "{v}");
    assert_eq!(v["error"]["code"], "no_question", "{v}");
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&json!({"content": "no such row", "question": ASK_QUESTION, "choice": 1}).to_string()),
    );
    assert_eq!(status, 404, "{v}");
    assert_eq!(v["error"]["code"], "no_row", "{v}");

    // The operator's own row is completed through the TUI's frame, and a repeat moves nothing.
    let done = r#"{"content":"Pin the card dock","status":"completed"}"#;
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(done));
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["accepted"], true, "{v}");
    assert_eq!(v["changed"], true, "{v}");
    assert_eq!(v["status"], "completed", "{v}");
    assert_eq!(v["by"], "operator", "{v}");
    wait_until("the operator's row is done", || {
        board(&world)
            .iter()
            .any(|t| t.content == "Pin the card dock" && t.status == TodoStatus::Completed)
    });
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(done));
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["changed"], false, "a repeat is the same state: {v}");
    // The model's row is the model's to move, and a row the board lacks is named.
    let (status, v) = json_call(
        addr,
        "PATCH",
        &todos,
        Some(TOKEN_A),
        Some(&json!({"content": ASK_ROW, "status": "completed"}).to_string()),
    );
    assert_eq!(status, 403, "{v}");
    assert_eq!(v["error"]["code"], "not_yours", "{v}");
    let (status, v) = json_call(
        addr,
        "PATCH",
        &todos,
        Some(TOKEN_A),
        Some(r#"{"content":"no such row","status":"completed"}"#),
    );
    assert_eq!(status, 404, "{v}");
    assert_eq!(v["error"]["code"], "no_row", "{v}");
}

/// A Claude Code seat's board lives in its bridge: the answer is written in the store the bridge
/// adopts from (which is what wakes the seat), and a state on the operator's own row is dropped in
/// the bridge's filed folder, which its sweep adopts - never the store under the board. A repeat
/// of either, before or after the sweep, is the same act; the model's row is not theirs to move.
#[test]
fn a_cc_seats_answer_is_adopted_from_the_store_and_its_own_row_moves_by_file() {
    let _env = lock_env();
    let world = World::start("ccans", vec![Script::Text("unused".into())]);
    let room = Coordinator::start("ccans");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let _cc = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_seat_todos(
            SEAT,
            &[
                asking_operator_row(),
                board_row("review the routes", TodoStatus::Pending, TodoBy::Operator),
                board_row("write the parser", TodoStatus::InProgress, TodoBy::Model),
            ],
        )
        .expect("the seat's board");
    // The bridge, as it holds the board: built over the store before the head writes to it.
    let heads = Arc::new(Mutex::new(std::collections::HashMap::new()));
    let bridge = letibot_bridge::seat::Seat::new("cc@x", SEAT, world.store_path.clone(), heads);
    let todos = format!("/v1/seats/{SEAT}/todos");
    let answer = format!("{todos}/answer");

    let said =
        json!({"content": ASK_ROW, "question": ASK_QUESTION, "text": "neither - use sqlite"});
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&said.to_string()),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["reply"], "the operator wrote: \"neither - use sqlite\"",
        "{v}"
    );
    assert_eq!(v["already"], false, "{v}");
    assert_eq!(
        stored_answer(&store.seat_todos(SEAT).expect("the board"), ASK_QUESTION).as_deref(),
        Some("the operator wrote: \"neither - use sqlite\"")
    );
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&said.to_string()),
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["already"], true, "{v}");
    assert_eq!(
        v["reply"], "the operator wrote: \"neither - use sqlite\"",
        "{v}"
    );
    // The bridge adopts the answer once: the note is what wakes a waiting seat.
    let notes = bridge.adopt_answers();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with("[answer] on \"deploy the staging box\""),
        "{notes:?}"
    );
    assert!(
        bridge.rows().iter().any(|r| r.content == ASK_ROW
            && r.needs
                .iter()
                .any(|n| matches!(n, TodoNeed::Answered { .. }))),
        "{:?}",
        bridge.rows()
    );
    assert!(bridge.adopt_answers().is_empty(), "adopted once");

    // A question the row is not waiting on is refused before the store is touched.
    let (status, v) = json_call(
        addr,
        "POST",
        &answer,
        Some(TOKEN_A),
        Some(&json!({"content": ASK_ROW, "question": "another one?", "choice": 1}).to_string()),
    );
    assert_eq!(status, 409, "{v}");
    assert_eq!(v["error"]["code"], "no_question", "{v}");

    // The operator's own row moves by a file; a repeat inside the sweep's second is not a second
    // file, and after the sweep the store says the same thing.
    let done = r#"{"content":"review the routes","status":"completed"}"#;
    let dir = letibot_bridge::seat::filed_dir(&world.store_path, SEAT);
    let _ = std::fs::remove_dir_all(&dir);
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(done));
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["changed"], true, "{v}");
    let files = || std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(files(), 1, "one act, one file");
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(done));
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["changed"], false, "{v}");
    assert_eq!(files(), 1, "the repeat filed nothing");
    let (status, v) = json_call(
        addr,
        "PATCH",
        &todos,
        Some(TOKEN_A),
        Some(r#"{"content":"write the parser","status":"completed"}"#),
    );
    assert_eq!(status, 403, "{v}");
    assert_eq!(v["error"]["code"], "not_yours", "{v}");
    assert_eq!(files(), 1, "a refused move files nothing");
    let notes = bridge.adopt_filed();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with("[done] the operator marked \"review the routes\""),
        "{notes:?}"
    );
    assert!(
        store
            .seat_todos(SEAT)
            .expect("the board")
            .iter()
            .any(|r| r.content == "review the routes" && r.status == TodoStatus::Completed),
        "the bridge wrote the move through"
    );
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(done));
    assert_eq!(status, 202, "{v}");
    assert_eq!(
        v["changed"], false,
        "after the sweep the row is already there: {v}"
    );

    // The one move the operator has on the model's row: set it aside, and put it back.
    let aside = r#"{"content":"write the parser","status":"postponed"}"#;
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(aside));
    assert_eq!(status, 202, "{v}");
    assert_eq!(v["changed"], true, "{v}");
    let notes = bridge.adopt_filed();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].starts_with("[aside] the operator set your row \"write the parser\""),
        "{notes:?}"
    );
    assert!(
        store
            .seat_todos(SEAT)
            .expect("the board")
            .iter()
            .any(|r| r.content == "write the parser"
                && r.status == TodoStatus::Postponed
                && r.by == TodoBy::Model),
        "set aside, and still the model's row"
    );
    let back = r#"{"content":"write the parser","status":"pending"}"#;
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(back));
    assert_eq!(status, 202, "{v}");
    let notes = bridge.adopt_filed();
    assert!(
        notes[0].starts_with("[pending] the operator put your row"),
        "{notes:?}"
    );
    let (status, v) = json_call(addr, "PATCH", &todos, Some(TOKEN_A), Some(back));
    assert_eq!(
        status, 403,
        "a row not set aside is not the operator's to open: {v}"
    );
    assert_eq!(v["error"]["code"], "not_yours", "{v}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session seat whose session is not open has its board in the store, and the answer is written
/// there - the session reads it when it next opens, as a relayed card's answer is - unless another
/// live process holds the session: then the board is that process's and nothing is written. A move
/// needs the daemon, as the TUI's pane does.
#[test]
fn a_stopped_sessions_board_is_answered_where_it_is_stored_unless_it_is_held() {
    let _env = lock_env();
    let world = World::start("stopans", vec![Script::Text("unused".into())]);
    let room = Coordinator::start("stopans");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const STOPPED: &str = "s-head-stored-ask";
    const HELD: &str = "s-head-held-ask";
    stored_session(&world, STOPPED, "stored, asking");
    stored_session(&world, HELD, "held, asking");
    let _a = seated(
        &room.socket(),
        STOPPED,
        letibot_room::Seat::Session,
        "lab2x1/s-head-stored-ask",
        "stored",
    );
    let _b = seated(
        &room.socket(),
        HELD,
        letibot_room::Seat::Session,
        "lab2x1/s-head-held-ask",
        "held",
    );
    let store = Store::open(&world.store_path).expect("the store");
    for id in [STOPPED, HELD] {
        store
            .put_todos(id, &[asking_operator_row()])
            .expect("the stored board");
    }
    store
        .claim_session_writer(
            HELD,
            "box2/4242/1",
            4242,
            "box2",
            letibot_sessionlog::registry::now_ms(),
            0,
        )
        .expect("a process on another box holds it");

    let answer = "/v1/seats/lab2x1/s-head-stored-ask/todos/answer";
    let said = json!({"content": ASK_ROW, "question": ASK_QUESTION, "abstain": true});
    let (status, v) = json_call(addr, "POST", answer, Some(TOKEN_A), Some(&said.to_string()));
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        v["reply"], "the operator abstained — they will not decide this one",
        "{v}"
    );
    assert_eq!(
        stored_answer(&store.todos(STOPPED).expect("the board"), ASK_QUESTION).as_deref(),
        Some("the operator abstained — they will not decide this one")
    );
    let (status, v) = json_call(addr, "POST", answer, Some(TOKEN_A), Some(&said.to_string()));
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["already"], true, "{v}");

    let (status, v) = json_call(
        addr,
        "POST",
        "/v1/seats/lab2x1/s-head-held-ask/todos/answer",
        Some(TOKEN_A),
        Some(&json!({"content": ASK_ROW, "question": ASK_QUESTION, "choice": 1}).to_string()),
    );
    assert_eq!(status, 409, "{v}");
    assert_eq!(v["error"]["code"], "held_elsewhere", "{v}");
    assert!(
        still_asks(&store.todos(HELD).expect("the board")),
        "a held session's board was written behind its holder's back"
    );
    let (status, v) = json_call(
        addr,
        "PATCH",
        "/v1/seats/lab2x1/s-head-stored-ask/todos",
        Some(TOKEN_A),
        Some(r#"{"content":"no such row","status":"completed"}"#),
    );
    assert_eq!(status, 502, "{v}");
    assert_eq!(v["error"]["code"], "no_daemon", "{v}");
}

/// The seat's DM thread and the `dm` room are one history: a line said through either route is
/// read by both with the same `seq`, and the thread is that room filtered to the seat's own names -
/// another seat's line is the other thread's and stays out of this one.
#[test]
fn a_seats_dm_thread_and_the_dm_room_read_one_history() {
    let _env = lock_env();
    let world = World::start("onedm", vec![Script::Text("unused".into())]);
    let room = Coordinator::start("onedm");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    const SEAT: &str = "lab2x1/cc-2e4a9c1b-8f3d-4a11-9b2c-0123456789ab";
    let client = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        SEAT,
        "cc-seat",
    );
    let other = seated(
        &room.socket(),
        "other",
        letibot_room::Seat::External,
        "lab2x1/cc-other",
        "other-seat",
    );
    let (status, v) = json_call(
        addr,
        "POST",
        &format!("/v1/seats/{SEAT}/messages"),
        Some(TOKEN_A),
        Some(r#"{"text":"via the seats route"}"#),
    );
    assert_eq!(status, 201, "{v}");
    let via_seats = v["seq"].as_u64().expect("the seq");
    let (status, v) = json_call(
        addr,
        "POST",
        "/v1/rooms/dm/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"via the rooms route","to":"cc@lab2x1"}"#),
    );
    assert_eq!(status, 201, "{v}");
    let via_rooms = v["seq"].as_u64().expect("the seq");
    for (who, id, text) in [
        (&client, "seat-dm-1", "the seat's reply"),
        (&other, "other-dm-1", "another seat's line"),
    ] {
        let sent = who
            .request(&letibot_room::Request::Dm {
                id: id.into(),
                to: "operator".into(),
                text: text.into(),
                thread: None,
                attachments: Vec::new(),
            })
            .expect("a dm to the operator");
        assert!(
            matches!(sent, letibot_room::Response::Said { .. }),
            "{sent:?}"
        );
    }
    let (_, whole) = json_call(
        addr,
        "GET",
        "/v1/rooms/dm/messages?since=0",
        Some(TOKEN_A),
        None,
    );
    let (_, thread) = json_call(
        addr,
        "GET",
        &format!("/v1/seats/{SEAT}/messages?since=0"),
        Some(TOKEN_A),
        None,
    );
    assert_eq!(thread["last_seq"], whole["last_seq"], "{thread} vs {whole}");
    let lines = thread["messages"].as_array().expect("the thread");
    assert_eq!(
        lines.len(),
        3,
        "two of the operator's and the seat's own: {thread}"
    );
    for line in lines {
        assert!(
            whole["messages"].as_array().unwrap().contains(line),
            "every line of the thread is the room's, byte for byte: {line} vs {whole}"
        );
    }
    let room_lines = whole["messages"].as_array().expect("the room");
    assert_eq!(
        room_lines.len(),
        4,
        "the other seat's line is in the room too: {whole}"
    );
    assert!(
        room_lines
            .iter()
            .any(|m| m["seq"] == via_seats && m["text"] == "via the seats route"),
        "{whole}"
    );
    assert!(
        room_lines
            .iter()
            .any(|m| m["seq"] == via_rooms && m["text"] == "via the rooms route"),
        "{whole}"
    );
    assert!(
        lines.iter().all(|m| m["text"] != "another seat's line"),
        "another seat's thread is not this one's: {thread}"
    );
}

/// The data of every whole `name` event in an events stream's text so far.
fn named_events(body: &str, name: &str) -> Vec<Value> {
    let whole = match body.rfind('\n') {
        Some(end) => &body[..end],
        None => "",
    };
    let mut out = Vec::new();
    let mut current = "";
    for line in whole.lines() {
        if let Some(event) = line.strip_prefix("event: ") {
            current = event.trim();
        } else if let Some(data) = line.strip_prefix("data: ") {
            if current == name {
                out.push(serde_json::from_str(data).unwrap_or_else(|e| panic!("{e}: {data}")));
            }
            current = "";
        }
    }
    out
}

/// Read an events stream until it has carried `n` events named `name`.
fn read_events(s: &mut TcpStream, name: &str, n: usize) -> Vec<Value> {
    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    loop {
        let got = named_events(&acc, name);
        if got.len() >= n {
            return got;
        }
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => return got,
            Ok(k) => acc.push_str(&String::from_utf8_lossy(&buf[..k])),
        }
    }
}

/// A pin made from the TUI's operator seat and a seat's reaction reach the chat's rooms stream as
/// `mark` events with the whole marks of the line, and the chat's own pin is told once.
#[test]
fn a_mark_made_elsewhere_reaches_the_rooms_stream() {
    let _env = lock_env();
    let world = World::start("rmlive", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("rmlive");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let seq = seat_says(&writer, "host", "the gate is green on lab");
    let mut stream = request(addr, "GET", "/v1/rooms/events", Some(TOKEN_A), None);
    let head = read_until(&mut stream, "\r\n\r\n");
    assert!(head.contains("text/event-stream"), "{head}");

    let tui = operator_seat(&room.socket());
    let pinned = tui
        .request(&letibot_room::Request::Pin {
            room: "host".into(),
            seq,
            on: true,
        })
        .expect("the TUI's pin");
    assert!(
        matches!(pinned, letibot_room::Response::Marked { .. }),
        "{pinned:?}"
    );
    let marks = read_events(&mut stream, "mark", 1);
    assert_eq!(marks.len(), 1, "{marks:?}");
    assert_eq!(marks[0]["room"], "host");
    assert_eq!(marks[0]["seq"], seq);
    assert_eq!(marks[0]["pinned"]["by"], "operator");
    assert_eq!(marks[0]["pinned"]["text"], "the gate is green on lab");
    assert_eq!(marks[0]["pinned"]["author"], "s-writer");
    assert_eq!(marks[0]["reactions"], json!([]));

    writer
        .request(&letibot_room::Request::React {
            room: "host".into(),
            seq,
            word: "+1".into(),
            on: true,
        })
        .expect("the seat's reaction");
    let marks = read_events(&mut stream, "mark", 1);
    assert_eq!(
        marks[0]["reactions"],
        json!([{ "emoji": "+1", "count": 1, "by": ["s-writer@lab2x1"], "mine": false }]),
        "{marks:?}"
    );
    assert!(marks[0]["pinned"].is_object(), "the whole marks: {marks:?}");

    // The chat's own reaction: fanned by head-api, and the room does not push it back to it.
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/reactions",
        Some(TOKEN_A),
        Some(&json!({ "seq": seq, "emoji": "ok" }).to_string()),
    );
    assert_eq!(status, 200, "{body}");
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"after the marks"}"#),
    );
    assert_eq!(status, 201, "{body}");
    let rest = read_until(&mut stream, "after the marks");
    let own = named_events(&rest, "mark");
    assert_eq!(own.len(), 1, "one event for the chat's own mark: {rest}");
    assert_eq!(own[0]["reactions"][1]["emoji"], "ok", "{rest}");
    drop(tui);
    drop(writer);
}

/// A pinned `announce` is a banner until it is unpinned; a pinned plain line never is, and a key
/// that is not the owner's reads none.
#[test]
fn a_pinned_announce_is_listed_until_it_is_unpinned() {
    let _env = lock_env();
    let world = World::start("banner", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("banner");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let writer = seat(&room.socket(), "s-writer");
    let said = seat_says(&writer, "host", "lab reboots at noon, back by 12:20");
    let (status, body) = call(
        addr,
        "POST",
        "/v1/rooms/host/messages",
        Some(TOKEN_A),
        Some(r#"{"text":"a plain line","kind":"post"}"#),
    );
    assert_eq!(status, 201, "{body}");
    let plain = serde_json::from_str::<Value>(&body).unwrap()["seq"]
        .as_u64()
        .expect("the plain line's seq");
    let list = || {
        let (status, body) = call(addr, "GET", "/v1/rooms/announcements", Some(TOKEN_A), None);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<Value>(&body).unwrap()["announcements"].clone()
    };
    assert_eq!(list(), json!([]), "nothing pinned, no banner");

    for seq in [said, plain] {
        let body = json!({ "seq": seq }).to_string();
        let (status, answer) = call(
            addr,
            "POST",
            "/v1/rooms/host/pins",
            Some(TOKEN_A),
            Some(&body),
        );
        assert_eq!(status, 200, "{answer}");
    }
    let up = list();
    assert_eq!(up.as_array().map(Vec::len), Some(1), "{up}");
    assert_eq!(up[0]["room"], "host", "{up}");
    assert_eq!(up[0]["seq"], said, "{up}");
    assert_eq!(up[0]["text"], "lab reboots at noon, back by 12:20", "{up}");
    assert_eq!(up[0]["by"], "operator", "{up}");

    let (status, _) = call(addr, "GET", "/v1/rooms/announcements", Some(TOKEN_B), None);
    assert_eq!(status, 403, "owner-only");
    let (status, _) = call(
        addr,
        "POST",
        "/v1/rooms/announcements",
        Some(TOKEN_A),
        Some("{}"),
    );
    assert_eq!(status, 405);

    let body = json!({ "seq": said, "on": false }).to_string();
    let (status, answer) = call(
        addr,
        "POST",
        "/v1/rooms/host/pins",
        Some(TOKEN_A),
        Some(&body),
    );
    assert_eq!(status, 200, "{answer}");
    assert_eq!(list(), json!([]), "unpinned is resolved");
    drop(writer);
}

/// A pasted picture said to a seat by its printed handle, as the chat's dm composer sends it:
/// uploaded first, then one line in `dm` naming the blob, with words and without.
#[test]
fn a_dm_carries_a_pasted_picture_to_a_seat_by_its_handle() {
    let _env = lock_env();
    let world = World::start("dmpic", vec![Script::Text("unused".into())]);
    let room = Coordinator::start("dmpic");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let seat = seated(
        &room.socket(),
        "cc",
        letibot_room::Seat::External,
        "lab2x1/cc-053ad213-0000-0000-0000-000000000000",
        "letibot",
    );
    let png = letibot_transcript::testing::png(64, 32);
    let (status, _, body) = raw_call(
        addr,
        "POST",
        "/v1/rooms/blobs",
        TOKEN_A,
        &[("X-Filename", "image.png")],
        &png,
    );
    let body = String::from_utf8_lossy(&body).to_string();
    assert_eq!(status, 201, "{body}");
    let id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    for said in [
        json!({ "text": "look", "to": "letibot@lab2x1", "attachments": [{ "id": id, "name": "image.png" }] }),
        json!({ "text": "", "to": "letibot@lab2x1", "attachments": [{ "id": id, "name": "image.png" }] }),
    ] {
        let (status, v) = json_call(
            addr,
            "POST",
            "/v1/rooms/dm/messages",
            Some(TOKEN_A),
            Some(&said.to_string()),
        );
        assert_eq!(status, 201, "{said}: {v}");
    }
    let read = seat
        .request(&letibot_room::Request::Read {
            room: "dm".into(),
            since: 0,
            last: None,
            thread: None,
            before: None,
        })
        .expect("the seat reads its dms");
    match read {
        letibot_room::Response::History(h) => assert_eq!(
            h.rows
                .iter()
                .filter(|m| m.author == "operator" && m.attachments.len() == 1)
                .count(),
            2,
            "{h:?}"
        ),
        other => panic!("the seat's dm read: {other:?}"),
    }
}

/// A chat stores `title@box` once. After a rename the old name still reaches the session, live or
/// stopped, while every list shows the new title.
#[test]
fn a_renamed_session_answers_to_the_name_a_chat_stored() {
    let _env = lock_env();
    let world = World::start("renamed", vec![Script::Text("ok".into())]);
    expose(&world);
    const SLEEPING: &str = "s-head-renamed-sleeping";
    stored_and_exposed(&world, SLEEPING, "old sleeper");
    let store = Store::open(&world.store_path).expect("the store");
    store.set_title(&world.session, "alpha").expect("a title");
    let addr = start_server(&world);
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"alpha@testbox\""), "{body}");
    assert!(body.contains("\"old sleeper@testbox\""), "{body}");

    store.set_title(&world.session, "beta").expect("a rename");
    store.set_title(SLEEPING, "new sleeper").expect("a rename");
    let (status, body) = call(addr, "GET", "/v1/models", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"beta@testbox\""),
        "the current title: {body}"
    );
    assert!(!body.contains("alpha@testbox"), "{body}");

    let (status, body) = call(
        addr,
        "GET",
        "/v1/sessions/alpha@testbox/status",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "the name a chat stored still answers: {body}");
    let (status, body) = call(
        addr,
        "GET",
        "/v1/sessions/alpha/status",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "a bare earlier title too: {body}");
    let (status, body) = call(
        addr,
        "GET",
        "/v1/sessions/old%20sleeper@testbox/status",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 200, "a stopped session's earlier name: {body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["state"], "stopped", "{body}");
    let (status, _) = call(
        addr,
        "GET",
        "/v1/sessions/never@testbox/status",
        Some(TOKEN_A),
        None,
    );
    assert_eq!(status, 404, "a name no session ever held");
}

/// Projects slice 1: the registry names folders per box, sessions and seats are grouped under the
/// project their folder is in, and an unnamed folder is an auto-project by its label.
#[test]
fn projects_group_sessions_and_seats_by_the_registry() {
    let _env = lock_env();
    let world = World::start("projects", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("projects");
    let reg = world.dir.path().join("projects.toml");
    std::fs::write(
        &reg,
        format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\", lab1x2 = \"/elsewhere/demo\" }}\n\
             prefer = [\"lab1x2\"]\nmodel = \"darwin\"\nlake = true\n",
            world.worktree()
        ),
    )
    .unwrap();
    let other = world.dir.path().join("other-folder");
    std::fs::create_dir_all(&other).unwrap();
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: "s-head-proj-other".into(),
            title: Some("elsewhere".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: other.display().to_string(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    store.set_remote_control("s-head-proj-other", true).unwrap();
    // A package clone: a worktree of the project's repository, under the cache.
    let clone = world.dir.path().join("cache/gc/box/s-pk/wt/fix");
    std::fs::create_dir_all(&clone).unwrap();
    std::fs::write(
        clone.join(".git"),
        format!("gitdir: {}/.git/worktrees/fix\n", world.worktree()),
    )
    .unwrap();
    store
        .put_session(&SessionRecord {
            id: "s-head-proj-clone".into(),
            title: Some("a package".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: clone.display().to_string(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    store.set_remote_control("s-head-proj-clone", true).unwrap();
    put_board(
        &world,
        &[board_row(
            "ship projects",
            TodoStatus::InProgress,
            TodoBy::Model,
        )],
    );
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let session_seat = letibot_room::SeatId::of_session("lab2x1", &world.session).to_string();
    let _seat = seated(
        &room.socket(),
        &world.session,
        letibot_room::Seat::Session,
        &session_seat,
        "sess",
    );

    let (status, body) = call(addr, "GET", "/v1/projects", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let rows = v["projects"].as_array().expect("projects");
    let demo = rows.iter().find(|p| p["name"] == "demo").expect("demo");
    assert_eq!(demo["registered"], true, "{body}");
    assert_eq!(demo["prefer"], json!(["lab1x2", "lab2x1"]), "{body}");
    assert_eq!(demo["default_box"], "lab1x2", "{body}");
    assert_eq!(demo["boxes"][0]["box"], "lab1x2", "{body}");
    assert_eq!(demo["boxes"][1]["folder"], world.worktree(), "{body}");
    assert_eq!(demo["model"], "darwin", "{body}");
    assert_eq!(
        demo["sessions"], 2,
        "the package clone is the project's: {body}"
    );
    assert_eq!(demo["live"], 1, "{body}");
    assert_eq!(demo["seats"], 1, "{body}");
    assert_eq!(demo["open_rows"], 1, "{body}");
    assert!(
        rows.iter().all(|p| p["name"] != "fix"),
        "a clone is no auto-project: {body}"
    );
    let auto = rows
        .iter()
        .find(|p| p["name"] == "other-folder")
        .expect("the auto-project");
    assert_eq!(auto["registered"], false, "{body}");
    assert_eq!(auto["sessions"], 1, "{body}");
    assert_eq!(auto["live"], 0, "{body}");

    let (status, body) = call(addr, "GET", "/v1/projects/demo", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let one: Value = serde_json::from_str(&body).unwrap();
    let live = one["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == world.session.as_str())
        .expect("the live session");
    assert_eq!(live["project"], "demo", "{body}");
    assert_eq!(one["seats"][0]["seat_id"], session_seat, "{body}");
    assert_eq!(one["seats"][0]["project_name"], "demo", "{body}");
    assert_eq!(
        one["board"][0]["rows"][0]["content"], "ship projects",
        "{body}"
    );
    let key = letibot_room::project_key(&world.worktree());
    assert!(
        one["rooms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["room"] == format!("project/{key}") && r["box"] == "lab2x1"),
        "{body}"
    );

    let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    for row in v["sessions"].as_array().unwrap() {
        let want = if row["id"] == "s-head-proj-other" {
            "other-folder"
        } else {
            "demo"
        };
        assert_eq!(row["project"], want, "{body}");
    }
    let (status, body) = call(addr, "GET", "/v1/rooms/who", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"project_name\":\"demo\""), "{body}");
    let (status, body) = call(addr, "GET", "/v1/seats", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"project\":\"demo\""), "{body}");

    let (status, body) = call(addr, "GET", "/v1/projects/nope", Some(TOKEN_A), None);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("no_project"), "{body}");
    let (status, _) = call(addr, "GET", "/v1/projects", Some(TOKEN_B), None);
    assert_eq!(status, 403, "owner-only");
    let (status, _) = call(addr, "DELETE", "/v1/projects", Some(TOKEN_A), None);
    assert_eq!(status, 405);
    let (status, body) = call(addr, "POST", "/v1/projects", Some(TOKEN_A), Some("{}"));
    assert_eq!(status, 400, "a project needs a name: {body}");
    assert!(body.contains("invalid_project"), "{body}");

    std::fs::write(&reg, "[project.bad]\nprefer = [\"x\"]\n").unwrap();
    let (status, body) = call(addr, "GET", "/v1/projects", Some(TOKEN_A), None);
    assert_eq!(status, 500, "{body}");
    assert!(body.contains("registry_unreadable"), "{body}");
}

/// A linked box's seat is placed by the project key its own box names, not by the repository
/// label its roster line carries: two registered projects can share one folder label, and the key
/// says which. `lab1x1` is linked here and its seat announced under the second of the two.
#[test]
fn a_linked_box_seat_is_placed_by_the_project_key_its_box_sent() {
    let _env = lock_env();
    let world = World::start("projects-linked", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("projects-linked");
    let here = peer_on(&room.server, "lab2x1");
    let far = linked_box("projects-linked-far", "lab1x1");
    let reg = world.dir.path().join("projects.toml");
    std::fs::write(
        &reg,
        "[project.one]\nfolders = { lab1x1 = \"/elsewhere/one/demo\" }\n\
         [project.two]\nfolders = { lab1x1 = \"/elsewhere/two/demo\" }\n",
    )
    .unwrap();
    let two = letibot_room::project_key("/elsewhere/two/demo");
    far.peer.publish(vec![
        letibot_room::peer::SeatProfile::new(
            "lab1x1/cc-1",
            &letibot_room::peer::RepoIdentity::named("github.com/o/r/demo@1a2b3c4d"),
            "main",
            "the parser",
        )
        .with_project(&two),
    ]);
    far.peer.connect_at(here.addr());
    wait_until("the far seat to be announced", || here.holds("lab1x1/cc-1"));
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    let (status, body) = call(addr, "GET", "/v1/seats", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let seat = v["seats"]
        .as_array()
        .expect("seats")
        .iter()
        .find(|s| s["id"] == "lab1x1/cc-1")
        .unwrap_or_else(|| panic!("the linked seat is listed: {body}"));
    assert_eq!(seat["project"], "two", "its box's key placed it: {body}");

    let (status, body) = call(addr, "GET", "/v1/projects", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let rows = v["projects"].as_array().expect("projects");
    let two_row = rows
        .iter()
        .find(|p| p["name"] == "two")
        .unwrap_or_else(|| panic!("project two: {body}"));
    assert_eq!(two_row["seats"], 1, "{body}");
    let one_row = rows
        .iter()
        .find(|p| p["name"] == "one")
        .unwrap_or_else(|| panic!("project one: {body}"));
    assert_eq!(
        one_row["seats"], 0,
        "the label alone would have picked it: {body}"
    );
}

/// A package session placed on another box: its row keeps the clone this box cut, whose `.git`
/// file names the repository, so the session is that repository's project and no auto-project.
#[test]
fn a_package_placed_on_another_box_is_its_origin_projects() {
    let _env = lock_env();
    let world = World::start("projects-placed", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("projects-placed");
    let reg = world.dir.path().join("projects.toml");
    std::fs::write(
        &reg,
        format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\n",
            world.worktree()
        ),
    )
    .unwrap();
    let clone = world
        .dir
        .path()
        .join("cache/gc/lab2x1/s-head-proj-far/wt/fix");
    std::fs::create_dir_all(&clone).unwrap();
    std::fs::write(
        clone.join(".git"),
        format!("gitdir: {}/.git/worktrees/fix\n", world.worktree()),
    )
    .unwrap();
    // The daemon placed its tools on lab1x2: the record beside its socket says so.
    let socket = world
        .rundir
        .join(format!("{}.sock", letibot_bridge::daemon::key(&clone)));
    std::fs::write(&socket, "").unwrap();
    letibot_sessionlog::placement::write(&socket, "host:lab1x2").unwrap();
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: "s-head-proj-far".into(),
            title: Some("a package on lab1x2".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: clone.display().to_string(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    store.set_remote_control("s-head-proj-far", true).unwrap();
    let addr = start_server_full(&world, None, None, Some(room.socket()));

    let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let row = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "s-head-proj-far")
        .expect("the placed package");
    assert_eq!(row["host"], "lab1x2", "{body}");
    assert_eq!(
        row["project"], "demo",
        "the clone's origin repository: {body}"
    );

    let (status, body) = call(addr, "GET", "/v1/projects", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let rows = v["projects"].as_array().expect("projects");
    let demo = rows.iter().find(|p| p["name"] == "demo").expect("demo");
    assert_eq!(demo["sessions"], 2, "{body}");
    assert!(
        rows.iter().all(|p| p["name"] != "fix"),
        "a clone is no auto-project: {body}"
    );
    let (status, body) = call(addr, "GET", "/v1/projects/demo", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("s-head-proj-far"), "{body}");
}

/// This box's own name, as the chat spells the machine the session is on: a start names it and
/// lands here, not in `unknown_host` and not on a host of `hosts.toml`.
#[test]
fn a_start_names_this_box_by_its_own_name() {
    let _env = lock_env();
    let world = World::start("start-own-box", vec![Script::Text("started ok".into())]);
    expose(&world);
    let addr = start_server(&world);
    let (status, row) = start_session(addr, TOKEN_A, start_body(&world, json!({ "host": HOST })));
    assert_eq!(status, 201, "{row}");
    assert_eq!(row["host"], "local", "this box, not a placement: {row}");
    assert_eq!(row["workspace"], world.worktree(), "{row}");
    assert_eq!(row["live"], true, "{row}");
}

/// A registered project's folder is a folder a start may name before any session has worked in
/// it: `GET /v1/folders` lists what the store remembers, `projects.toml` names the projects.
#[test]
fn a_start_accepts_a_folder_a_registered_project_names() {
    let _env = lock_env();
    let world = World::start("start-regfolder", vec![Script::Text("started ok".into())]);
    expose(&world);
    let room = Coordinator::start("start-regfolder");
    let named = world.dir.path().join("Projects/demo");
    std::fs::create_dir_all(&named).unwrap();
    let reg = world.dir.path().join("projects.toml");
    std::fs::write(
        &reg,
        format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\n",
            named.display()
        ),
    )
    .unwrap();
    // The folder's daemon is the world's own: one socket reaches the session of that folder.
    let socket = world
        .rundir
        .join(format!("{}.sock", letibot_bridge::daemon::key(&named)));
    std::os::unix::fs::symlink(&world.socket, &socket).unwrap();
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let (status, row) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": named.display().to_string(), "host": "local" }),
    );
    assert_eq!(status, 201, "a registered project's folder: {row}");
    assert_eq!(row["workspace"], named.display().to_string(), "{row}");
    let id = row["id"].as_str().expect("the id").to_string();
    let (status, body) = call(addr, "GET", "/v1/sessions", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    let started = v["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id.as_str())
        .expect("the started session");
    assert_eq!(started["project"], "demo", "{body}");
    // A folder neither the store remembers nor the registry names is asked of the box.
    let stray = world.dir.path().join("stray");
    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": stray.display().to_string(), "host": "local" }),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "unknown_folder", "{v}");
    let (status, v) = start_session(addr, TOKEN_A, json!({ "folder": "rel/x", "host": "local" }));
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "invalid_request", "{v}");
}

fn registry(world: &World, text: &str) -> std::path::PathBuf {
    let reg = world.dir.path().join("projects.toml");
    std::fs::write(&reg, text).unwrap();
    reg
}

/// `{"project"}` in place of `folder`: the project's folder on the named box, its first candidate
/// when none is named.
#[test]
fn a_start_names_a_project_in_place_of_a_folder() {
    let _env = lock_env();
    let world = World::start("start-project", vec![Script::Text("started ok".into())]);
    expose(&world);
    let room = Coordinator::start("start-project");
    registry(
        &world,
        &format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\", boxb = \"/elsewhere/demo\" }}\n\
             prefer = [\"lab2x1\"]\nmode = \"read-only\"\n",
            world.worktree()
        ),
    );
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    for (body, code) in [
        (json!({ "project": "nope" }), "unknown_project"),
        (
            json!({ "project": "demo", "host": "boxc" }),
            "no_folder_on_host",
        ),
        (json!({ "project": "demo", "host": "boxb" }), "unknown_host"),
        (
            json!({ "project": "demo", "folder": world.worktree() }),
            "invalid_request",
        ),
    ] {
        let (status, v) = start_session(addr, TOKEN_A, body.clone());
        assert_eq!(
            (status, v["error"]["code"].as_str()),
            (400, Some(code)),
            "{body}: {v}"
        );
    }
    let (status, row) = start_session(addr, TOKEN_A, json!({ "project": "demo" }));
    assert_eq!(status, 201, "{row}");
    assert_eq!(row["workspace"], world.worktree(), "{row}");
    assert_eq!(row["host"], "local", "{row}");
    assert_eq!(row["project"], "demo", "{row}");
}

/// An "other folder": any directory the box has, started in as the box resolves it.
#[test]
fn a_start_accepts_another_folder_the_box_has() {
    let _env = lock_env();
    let world = World::start("start-other", vec![Script::Text("started ok".into())]);
    expose(&world);
    let room = Coordinator::start("start-other");
    let other = world.dir.path().join("Other/repo");
    std::fs::create_dir_all(&other).unwrap();
    let real = other.canonicalize().unwrap();
    let socket = world
        .rundir
        .join(format!("{}.sock", letibot_bridge::daemon::key(&real)));
    std::os::unix::fs::symlink(&world.socket, &socket).unwrap();
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let (status, row) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": format!("{}/", other.display()), "host": "local" }),
    );
    assert_eq!(status, 201, "{row}");
    assert_eq!(row["workspace"], real.display().to_string(), "{row}");
}

/// `POST /v1/folders/check`: what a folder is on its box, and the project it is in.
#[test]
fn a_folder_is_checked_on_its_box() {
    let _env = lock_env();
    let world = World::start("folder-check", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("folder-check");
    let repo = world.dir.path().join("Projects/demo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    registry(
        &world,
        &format!(
            "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\n",
            repo.display()
        ),
    );
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let check = |body: Value| {
        let (status, text) = call(
            addr,
            "POST",
            "/v1/folders/check",
            Some(TOKEN_A),
            Some(&body.to_string()),
        );
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let (status, v) = check(json!({ "host": "local", "folder": repo.display().to_string() }));
    assert_eq!(status, 200, "{v}");
    assert_eq!(
        (v["ok"].as_bool(), v["git"].as_bool()),
        (Some(true), Some(true)),
        "{v}"
    );
    assert_eq!(v["box"], "lab2x1", "{v}");
    assert_eq!(
        (v["project"].as_str(), v["registered"].as_bool()),
        (Some("demo"), Some(true))
    );
    let (status, v) = check(json!({ "host": "local", "folder": "/nonexistent/x" }));
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["ok"], false, "{v}");
    assert!(
        v["why"].as_str().unwrap_or("").contains("not a folder"),
        "{v}"
    );
    let (status, v) = check(json!({ "host": "local", "folder": "x" }));
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (400, Some("invalid_request")),
        "{v}"
    );
    let (status, v) = check(json!({ "host": "boxz", "folder": "/x" }));
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (400, Some("unknown_host")),
        "{v}"
    );
    let (status, _) = call(
        addr,
        "POST",
        "/v1/folders/check",
        Some(TOKEN_B),
        Some(&json!({ "host": "local", "folder": "/x" }).to_string()),
    );
    assert_eq!(status, 403, "the owner's alone");
}

/// Save as project: `PUT /v1/projects/{name}` appends a registry row, and the file's comments,
/// `[scheduler]` and schedule rows stay as written.
#[test]
fn save_as_project_appends_a_row_and_keeps_the_file() {
    let _env = lock_env();
    let world = World::start("save-project", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("save-project");
    let folder = world.dir.path().join("Projects/fresh");
    std::fs::create_dir_all(&folder).unwrap();
    let before = format!(
        "[scheduler]\nhub = \"lab2x1\"\n\n# The operator's notes.\n[project.demo]\n\
         folders = {{ lab2x1 = \"{}\" }}  # kept\n\n[project.demo.schedule.nightly]\n\
         when = \"cron 0 2 * * *\"\nrun = {{ command = [\"true\"], box = \"lab2x1\" }}\n",
        world.worktree()
    );
    let reg = registry(&world, &before);
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let put = |name: &str, body: Value, token: &str| {
        let (status, text) = call(
            addr,
            "PUT",
            &format!("/v1/projects/{name}"),
            Some(token),
            Some(&body.to_string()),
        );
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let body = json!({
        "folders": { "local": folder.display().to_string() },
        "prefer": ["local"],
        "model": "darwin",
    });
    let (status, _) = put("fresh", body.clone(), TOKEN_B);
    assert_eq!(status, 403, "the owner's alone");
    assert_eq!(std::fs::read_to_string(&reg).unwrap(), before);
    let (status, v) = put("fresh", body.clone(), TOKEN_A);
    assert_eq!(status, 201, "{v}");
    assert_eq!(
        (v["name"].as_str(), v["registered"].as_bool()),
        (Some("fresh"), Some(true))
    );
    assert_eq!(
        v["default_box"], "lab2x1",
        "`local` is written as this box's name: {v}"
    );
    assert!(v["sessions"].is_array(), "the one-project body: {v}");
    let after = std::fs::read_to_string(&reg).unwrap();
    assert!(after.starts_with(&before), "{after}");
    assert!(after.contains("[project.fresh]"), "{after}");
    let (status, v) = call(addr, "GET", "/v1/projects", Some(TOKEN_A), None);
    assert_eq!(status, 200, "{v}");
    assert!(v.contains("\"fresh\""), "{v}");
    for (name, body, status, code) in [
        ("fresh", body.clone(), 409, "project_exists"),
        ("demo", body.clone(), 409, "project_exists"),
        ("bad.name", body.clone(), 400, "invalid_project"),
        (
            "gone",
            json!({ "folders": { "local": "/nonexistent/gone" } }),
            400,
            "unknown_folder",
        ),
        ("empty", json!({ "folders": {} }), 400, "invalid_project"),
        (
            "far",
            json!({ "folders": { "boxz": "/x" } }),
            400,
            "unknown_host",
        ),
    ] {
        let (got, v) = put(name, body, TOKEN_A);
        assert_eq!(
            (got, v["error"]["code"].as_str()),
            (status, Some(code)),
            "{name}: {v}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&reg).unwrap(),
        after,
        "a refusal writes nothing"
    );
}

/// The store owns projects: create, rename, nest with a cycle check, and link/unlink a repo.
#[test]
fn projects_are_created_renamed_and_nested_in_the_store() {
    let _env = lock_env();
    let world = World::start("projects-store", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("projects-store");
    registry(&world, "");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let ask = |method: &str, path: &str, token: &str, body: Option<Value>| {
        let body = body.map(|b| b.to_string());
        let (status, text) = call(addr, method, path, Some(token), body.as_deref());
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let (status, alpha) = ask(
        "POST",
        "/v1/projects",
        TOKEN_A,
        Some(json!({ "name": "alpha" })),
    );
    assert_eq!(status, 201, "{alpha}");
    assert_eq!(alpha["name"], "alpha", "{alpha}");
    assert_eq!(alpha["id"], "alpha", "{alpha}");
    assert_eq!(alpha["parent"], Value::Null, "{alpha}");
    assert_eq!(alpha["registered"], true, "{alpha}");
    assert_eq!(alpha["linked_repos"], json!([]), "{alpha}");
    assert_eq!(alpha["checkouts"], json!([]), "{alpha}");
    let (status, beta) = ask(
        "POST",
        "/v1/projects",
        TOKEN_A,
        Some(json!({ "name": "beta", "parent": "alpha" })),
    );
    assert_eq!(status, 201, "{beta}");
    assert_eq!(beta["parent"], "alpha", "{beta}");
    let (status, renamed) = ask(
        "PATCH",
        "/v1/projects/beta",
        TOKEN_A,
        Some(json!({ "name": "gamma" })),
    );
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(renamed["name"], "gamma", "{renamed}");
    assert_eq!(renamed["id"], "beta", "a rename keeps the id: {renamed}");
    assert_eq!(renamed["parent"], "alpha", "{renamed}");
    // Both the new name and the stable id address it.
    for key in ["gamma", "beta"] {
        let (status, got) = ask("GET", &format!("/v1/projects/{key}"), TOKEN_A, None);
        assert_eq!(status, 200, "{key}: {got}");
        assert_eq!(got["name"], "gamma", "{got}");
    }
    // A child cannot become its parent's parent, nor itself its own.
    for (key, parent) in [("alpha", "gamma"), ("alpha", "alpha")] {
        let (status, v) = ask(
            "PATCH",
            &format!("/v1/projects/{key}"),
            TOKEN_A,
            Some(json!({ "parent": parent })),
        );
        assert_eq!(
            (status, v["error"]["code"].as_str()),
            (400, Some("project_cycle")),
            "{key}->{parent}: {v}"
        );
    }
    let (status, v) = ask(
        "PATCH",
        "/v1/projects/alpha",
        TOKEN_A,
        Some(json!({ "parent": "nope" })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (404, Some("no_parent")),
        "{v}"
    );
    let (status, v) = ask(
        "POST",
        "/v1/projects",
        TOKEN_A,
        Some(json!({ "name": "alpha" })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (409, Some("project_exists")),
        "{v}"
    );
    let (status, v) = ask(
        "POST",
        "/v1/projects",
        TOKEN_A,
        Some(json!({ "name": "bad.name" })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (400, Some("invalid_project")),
        "{v}"
    );
    let (status, v) = ask(
        "PATCH",
        "/v1/projects/nope",
        TOKEN_A,
        Some(json!({ "name": "x" })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (404, Some("no_project")),
        "{v}"
    );
    let (status, _) = ask(
        "POST",
        "/v1/projects",
        TOKEN_B,
        Some(json!({ "name": "other" })),
    );
    assert_eq!(status, 403, "owner-only");
    let (status, list) = ask("GET", "/v1/projects", TOKEN_A, None);
    assert_eq!(status, 200, "{list}");
    let names: Vec<&str> = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(
        names.contains(&"alpha") && names.contains(&"gamma"),
        "{list}"
    );
    assert!(
        !names.contains(&"other"),
        "the refused create wrote nothing: {list}"
    );
}

/// A repo is linked by its canonical remote URL, and a session worktree whose git remote matches
/// records its checkout `(box, path)` where the project's list reads it.
#[test]
fn a_linked_repo_lists_discovered_checkouts() {
    let _env = lock_env();
    let world = World::start("projects-repos", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("projects-repos");
    registry(&world, "");
    let repo = world.dir.path().join("Projects/letibot");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = git@github.com:deadtrickster/letibot.git\n",
    )
    .unwrap();
    let repo_s = repo.display().to_string();
    // A package clone cut from that repository: its `.git` file names the origin.
    let clone = world.dir.path().join("cache/gc/lab2x1/s-1/wt/fix");
    std::fs::create_dir_all(&clone).unwrap();
    std::fs::write(
        clone.join(".git"),
        format!("gitdir: {repo_s}/.git/worktrees/fix\n"),
    )
    .unwrap();
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: "s-proj-checkout".into(),
            title: None,
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: clone.display().to_string(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let ask = |method: &str, path: &str, token: &str, body: Option<Value>| {
        let body = body.map(|b| b.to_string());
        let (status, text) = call(addr, method, path, Some(token), body.as_deref());
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let (status, created) = ask(
        "POST",
        "/v1/projects",
        TOKEN_A,
        Some(json!({ "name": "terminal" })),
    );
    assert_eq!(status, 201, "{created}");
    let (status, linked) = ask(
        "POST",
        "/v1/projects/terminal/repos",
        TOKEN_A,
        Some(json!({ "remote_url": "https://github.com/deadtrickster/letibot.git" })),
    );
    assert_eq!(status, 200, "{linked}");
    assert_eq!(
        linked["linked_repos"],
        json!(["github.com/deadtrickster/letibot"]),
        "{linked}"
    );
    let (status, got) = ask("GET", "/v1/projects/terminal", TOKEN_A, None);
    assert_eq!(status, 200, "{got}");
    let checkouts = got["checkouts"].as_array().expect("checkouts");
    assert!(
        checkouts.iter().any(|c| {
            c["path"] == repo_s.as_str()
                && c["remote_url"] == "github.com/deadtrickster/letibot"
                && c["box"].as_str().is_some_and(|b| !b.is_empty())
        }),
        "the clone's origin checkout is discovered: {got}"
    );
    let (status, v) = ask(
        "POST",
        "/v1/projects/terminal/repos",
        TOKEN_A,
        Some(json!({ "remote_url": "/local/path" })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (400, Some("invalid_remote")),
        "{v}"
    );
    let (status, unlinked) = ask(
        "DELETE",
        "/v1/projects/terminal/repos",
        TOKEN_A,
        Some(json!({ "remote_url": "git@github.com:deadtrickster/letibot" })),
    );
    assert_eq!(status, 200, "{unlinked}");
    assert_eq!(unlinked["linked_repos"], json!([]), "{unlinked}");
    assert_eq!(
        unlinked["checkouts"],
        json!([]),
        "no link, no checkout listed: {unlinked}"
    );
    let (status, v) = ask(
        "DELETE",
        "/v1/projects/terminal/repos",
        TOKEN_A,
        Some(json!({ "remote_url": "git@github.com:deadtrickster/letibot" })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (404, Some("no_repo_link")),
        "{v}"
    );
}

/// A `projects.toml` row is imported once, keeping its id, and a rename edits the store row
/// rather than being overwritten by the next read.
#[test]
fn projects_toml_rows_import_once_and_keep_their_ids() {
    use letibot_tokencore::store::{ChangeState, OwnerKind, OwnerRow, PackageChange, PackageRow};
    let _env = lock_env();
    let world = World::start("projects-import", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("projects-import");
    let repo = world.dir.path().join("Projects/demo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(
        repo.join(".git/config"),
        "[remote \"origin\"]\n\turl = git@github.com:o/demo.git\n",
    )
    .unwrap();
    let repo_s = repo.display().to_string();
    registry(
        &world,
        &format!("[project.demo]\nfolders = {{ local = \"{repo_s}\" }}\n"),
    );
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_owner(&OwnerRow::live(
            "s-pkg-import",
            OwnerKind::Package,
            None,
            10,
        ))
        .unwrap();
    store
        .put_package(&PackageRow {
            id: "s-pkg-import".into(),
            name: "fix".into(),
            milestone: None,
            created_ms: 10,
            updated_ms: 20,
            changes: vec![PackageChange {
                project: "demo".into(),
                repo: repo_s.clone(),
                branch: "pk/1/fix".into(),
                base_sha: "a".repeat(40),
                state: ChangeState::Briefed,
                created_ms: 10,
                updated_ms: 20,
            }],
        })
        .unwrap();
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let ask = |method: &str, path: &str, token: &str, body: Option<Value>| {
        let body = body.map(|b| b.to_string());
        let (status, text) = call(addr, method, path, Some(token), body.as_deref());
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let (status, list) = ask("GET", "/v1/projects", TOKEN_A, None);
    assert_eq!(status, 200, "{list}");
    let demo = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "demo")
        .expect("demo imported");
    assert_eq!(demo["id"], "demo", "{demo}");
    assert_eq!(demo["registered"], true, "{demo}");
    assert_eq!(demo["linked_repos"], json!(["github.com/o/demo"]), "{demo}");
    assert!(
        demo["checkouts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["path"] == repo_s.as_str()),
        "the row's own checkout is recorded: {demo}"
    );
    let (status, renamed) = ask(
        "PATCH",
        "/v1/projects/demo",
        TOKEN_A,
        Some(json!({ "name": "demo-two" })),
    );
    assert_eq!(status, 200, "{renamed}");
    assert_eq!(
        (renamed["id"].as_str(), renamed["name"].as_str()),
        (Some("demo"), Some("demo-two")),
        "{renamed}"
    );
    let (status, list) = ask("GET", "/v1/projects", TOKEN_A, None);
    assert_eq!(status, 200, "{list}");
    let rows = list["projects"].as_array().unwrap();
    assert!(
        rows.iter().all(|p| p["name"] != "demo"),
        "the toml row is imported once, not remade: {list}"
    );
    let one = rows
        .iter()
        .find(|p| p["name"] == "demo-two")
        .expect("the renamed project");
    assert_eq!(one["id"], "demo", "{one}");
    let (status, got) = ask("GET", "/v1/projects/demo", TOKEN_A, None);
    assert_eq!(status, 200, "by stable id: {got}");
    assert_eq!(got["name"], "demo-two", "{got}");
    assert_eq!(
        got["packages"].as_array().map_or(0, Vec::len),
        1,
        "the package recorded under the old name is still the project's: {got}"
    );
}

/// A package over two projects: one row for the task, a change per repo, and each
/// project lists it once.
#[test]
fn a_package_is_read_whole_and_under_each_of_its_projects() {
    use letibot_tokencore::store::{ChangeState, OwnerKind, OwnerRow, PackageChange, PackageRow};
    let _env = lock_env();
    let world = World::start("packages", vec![Script::Text("ok".into())]);
    let room = Coordinator::start("packages");
    registry(
        &world,
        "[project.letibot]\nfolders = { lab2x1 = \"/w/letibot\" }\n\
         [project.rano]\nfolders = { lab2x1 = \"/w/rano\" }\n\
         [project.letichat]\nfolders = { lab2x1 = \"/w/letichat\" }\n",
    );
    let change = |project: &str, repo: &str, state| PackageChange {
        project: project.into(),
        repo: repo.into(),
        branch: "pk/12345678/fix".into(),
        base_sha: "a".repeat(40),
        state,
        created_ms: 10,
        updated_ms: 20,
    };
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_owner(&OwnerRow::live("s-pkg-1", OwnerKind::Package, None, 10))
        .unwrap();
    store
        .put_package(&PackageRow {
            id: "s-pkg-1".into(),
            name: "fix".into(),
            milestone: Some("visibility-2033".into()),
            created_ms: 10,
            updated_ms: 20,
            changes: vec![
                change("letibot", "/w/letibot", ChangeState::Pushed),
                change("letibot", "/w/letibot-web", ChangeState::Checked),
                change("rano", "/w/rano", ChangeState::Landed),
            ],
        })
        .expect("stored");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let get = |path: &str| {
        let (status, text) = call(addr, "GET", path, Some(TOKEN_A), None);
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };
    let json_change = |project: &str, repo: &str, state: &str| {
        json!({
            "project": project,
            "repo": repo,
            "branch": "pk/12345678/fix",
            "base_sha": "a".repeat(40),
            "state": state,
            "created_ms": 10,
            "updated_ms": 20,
        })
    };
    let want = json!({
        "id": "s-pkg-1",
        "name": "fix",
        "milestone": "visibility-2033",
        "state": "pushed",
        "owner_state": "live",
        "created_ms": 10,
        "updated_ms": 20,
        "changes": [
            json_change("letibot", "/w/letibot", "pushed"),
            json_change("letibot", "/w/letibot-web", "checked"),
            json_change("rano", "/w/rano", "landed"),
        ],
    });
    let (status, v) = get("/v1/packages");
    assert_eq!((status, &v), (200, &json!({ "packages": [want] })));
    let (status, v) = get("/v1/packages/s-pkg-1");
    assert_eq!((status, &v), (200, &want));
    let (status, v) = get("/v1/packages/s-nope");
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (404, Some("no_package")),
        "{v}"
    );
    for (project, packages) in [
        ("letibot", json!([want])),
        ("rano", json!([want])),
        ("letichat", json!([])),
    ] {
        let (status, v) = get(&format!("/v1/projects/{project}"));
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["packages"], packages, "{project}: {v}");
    }
    let (status, _) = call(addr, "GET", "/v1/packages", Some(TOKEN_B), None);
    assert_eq!(status, 403, "owner-only");
    let (status, _) = call(addr, "POST", "/v1/packages", Some(TOKEN_A), Some("{}"));
    assert_eq!(status, 405);
}

/// `$LETIBOT_GC_ROOT` in the world's own directory while a test holds the env lock.
struct GcRoot(std::path::PathBuf);

impl GcRoot {
    fn of(world: &World) -> GcRoot {
        let root = world.dir.path().join("gc");
        // SAFETY: under the binary's env lock, which the test holds for its whole run.
        unsafe { std::env::set_var("LETIBOT_GC_ROOT", &root) };
        GcRoot(root)
    }

    /// Every `<gc root>/<box>/<owner>/wt/<package>` there is.
    fn worktrees(&self) -> Vec<std::path::PathBuf> {
        let under = |dir: &Path| -> Vec<std::path::PathBuf> {
            std::fs::read_dir(dir)
                .map(|entries| entries.flatten().map(|e| e.path()).collect())
                .unwrap_or_default()
        };
        under(&self.0)
            .iter()
            .flat_map(|box_| under(box_))
            .flat_map(|owner| under(&owner.join("wt")))
            .collect()
    }
}

impl Drop for GcRoot {
    fn drop(&mut self) {
        // SAFETY: as above; the guard is dropped before the lock.
        unsafe { std::env::remove_var("LETIBOT_GC_ROOT") };
    }
}

/// The world's daemon answers for `folder` too: the socket of that folder is a link to its own.
fn serve_folder(world: &World, folder: &Path) {
    let real = folder.canonicalize().unwrap_or(folder.to_path_buf());
    for path in [folder, real.as_path()] {
        let socket = world
            .rundir
            .join(format!("{}.sock", letibot_bridge::daemon::key(path)));
        let _ = std::os::unix::fs::symlink(&world.socket, socket);
    }
}

/// Start a package while the world's daemon is made to serve the worktree the start cuts, whose
/// path carries an id nobody knows beforehand.
fn start_package(world: &World, gc: &GcRoot, addr: SocketAddr, body: Value) -> (u16, Value) {
    let before = gc.worktrees();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                for wt in gc.worktrees().iter().filter(|w| !before.contains(w)) {
                    serve_folder(world, wt);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let (status, text) = call(
            addr,
            "POST",
            head_api::PATH_SESSIONS,
            Some(TOKEN_A),
            Some(&body.to_string()),
        );
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    })
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository on a side branch one commit ahead of `main`, so a cut from the queue target and a
/// cut from the open checkout differ. Answers the folder and `main`'s commit.
fn repo_on_side(world: &World) -> (std::path::PathBuf, String) {
    let repo = world.dir.path().join("Projects/demo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo = repo.canonicalize().unwrap();
    git_in(&repo, &["init", "-q", "-b", "main"]);
    git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "main"]);
    let main = git_in(&repo, &["rev-parse", "HEAD"]);
    git_in(&repo, &["checkout", "-q", "-b", "side"]);
    git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "side"]);
    (repo, main)
}

/// `{"package"}` on a start: a worktree of its own on `pk/<id>/<name>`, cut from the repository's
/// queue target, with the brief as the first turn and the caller as the starter.
#[test]
fn a_package_start_makes_a_worktree_on_its_own_branch_and_says_it() {
    let _env = lock_env();
    let world = World::start("startpkg", vec![Script::Text("packaged ok".into())]);
    expose(&world);
    let gc = GcRoot::of(&world);
    let (repo, main) = repo_on_side(&world);
    let addr = start_server(&world);
    let (status, row) = start_package(
        &world,
        &gc,
        addr,
        json!({
            "package": "fix-it",
            "folder": repo.display().to_string(),
            "brief": "say packaged ok",
        }),
    );
    assert_eq!(status, 201, "{row}");
    let id = row["id"].as_str().expect("the id").to_string();
    assert_eq!(row["package"], "fix-it", "{row}");
    assert_eq!(row["live"], true, "{row}");
    assert_eq!(row["remote_control"], true, "a chat may talk to it: {row}");

    let branch = letibot_tools::lifecycle::branch_name(&id, "fix-it");
    assert_eq!(row["branch"], branch.as_str(), "{row}");
    assert_eq!(
        row["base_sha"],
        main.as_str(),
        "the queue target, not the open checkout's HEAD: {row}"
    );
    assert_eq!(row["base_from"], "main", "{row}");
    let worktree = std::path::PathBuf::from(row["worktree"].as_str().expect("the worktree"));
    assert_eq!(
        gc.worktrees()
            .iter()
            .map(|w| w.canonicalize().unwrap())
            .collect::<Vec<_>>(),
        vec![worktree.canonicalize().unwrap()],
        "one worktree, under the gc root: {row}"
    );
    assert_eq!(
        git_in(&worktree, &["symbolic-ref", "--short", "HEAD"]),
        branch
    );
    assert_eq!(git_in(&worktree, &["rev-parse", "HEAD"]), main);
    assert_eq!(
        git_in(&repo, &["symbolic-ref", "--short", "HEAD"]),
        "side",
        "the folder's own checkout is not moved"
    );

    wait_until("the brief reached the provider", || {
        world
            .fake
            .requests()
            .iter()
            .any(|r| r.contains("say packaged ok"))
    });
    assert_eq!(
        daemon_mode(&world, &id),
        "writes allowed",
        "the point a start opens at when none is named"
    );
    let store = Store::open(&world.store_path).expect("the store");
    assert_eq!(
        store.session_starter(&id).unwrap().as_deref(),
        Some("librechat:alice"),
        "the starter is the chat that asked"
    );
}

/// A body that names no package starts in the folder itself, in a repository as anywhere else.
#[test]
fn a_start_without_a_package_cuts_no_worktree() {
    let _env = lock_env();
    let world = World::start("startplain", vec![Script::Text("plain ok".into())]);
    expose(&world);
    let gc = GcRoot::of(&world);
    let (repo, _) = repo_on_side(&world);
    serve_folder(&world, &repo);
    let addr = start_server(&world);
    let (status, row) = start_session(
        addr,
        TOKEN_A,
        json!({ "folder": repo.display().to_string(), "host": "local" }),
    );
    assert_eq!(status, 201, "{row}");
    assert_eq!(row["workspace"], repo.display().to_string(), "{row}");
    for key in ["package", "worktree", "branch", "base_sha", "base_from"] {
        assert!(row.get(key).is_none(), "{key} is a package's: {row}");
    }
    assert!(gc.worktrees().is_empty(), "{:?}", gc.worktrees());
    assert_eq!(
        git_in(
            &repo,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"]
        ),
        "main\nside"
    );
}

/// What a package start refuses, each by a code and with nothing made.
#[test]
fn a_package_start_refuses_a_folder_that_is_no_repository_and_a_body_it_cannot_read() {
    let _env = lock_env();
    let world = World::start("startpkgbad", vec![Script::Text("never sent".into())]);
    expose(&world);
    let gc = GcRoot::of(&world);
    let (repo, _) = repo_on_side(&world);
    let addr = start_server(&world);

    let (status, v) = start_session(
        addr,
        TOKEN_A,
        json!({ "package": "fix-it", "folder": world.worktree(), "brief": "go" }),
    );
    assert_eq!(status, 400, "{v}");
    assert_eq!(v["error"]["code"], "not_a_repository", "{v}");
    let said = v["error"]["message"].as_str().unwrap();
    assert!(
        said.contains("not in a git repository") && said.contains("nothing was started"),
        "{said}"
    );

    let folder = repo.display().to_string();
    for body in [
        json!({ "package": "fix-it", "folder": folder }),
        json!({ "package": "fix-it", "folder": folder, "brief": "  " }),
        json!({ "package": "fix-it", "folder": folder, "brief": "a", "prompt": "b" }),
        json!({ "package": " ", "folder": folder, "brief": "go" }),
        json!({ "package": "../", "folder": folder, "brief": "go" }),
        json!({ "package": 7, "folder": folder, "brief": "go" }),
        json!({ "folder": folder, "host": "local", "brief": "go" }),
    ] {
        let (status, v) = start_session(addr, TOKEN_A, body.clone());
        assert_eq!(
            (status, v["error"]["code"].as_str()),
            (400, Some("invalid_request")),
            "{body}: {v}"
        );
    }
    assert_eq!(opened_ids(&world), Vec::<String>::new(), "nothing opened");
    assert!(gc.worktrees().is_empty(), "{:?}", gc.worktrees());
}

/// A package's point is the body's, else its project's row's - and `allow-all` only the body's.
#[test]
fn a_package_start_takes_its_projects_mode_but_never_an_unasked_allow_all() {
    let _env = lock_env();
    let world = World::start("startpkgrow", vec![Script::Text("row ok".into())]);
    expose(&world);
    let gc = GcRoot::of(&world);
    let room = Coordinator::start("startpkgrow");
    let (repo, _) = repo_on_side(&world);
    let row_with = |mode: &str| {
        registry(
            &world,
            &format!(
                "[project.demo]\nfolders = {{ lab2x1 = \"{}\" }}\nmode = \"{mode}\"\n",
                repo.display()
            ),
        )
    };
    row_with("allow-all");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let by_folder = json!({
        "package": "fix-it",
        "folder": repo.display().to_string(),
        "brief": "say row ok",
    });
    let by_project = json!({ "package": "fix-it", "project": "demo", "brief": "say row ok" });
    for body in [&by_folder, &by_project] {
        let (status, v) = start_session(addr, TOKEN_A, body.clone());
        assert_eq!(
            (status, v["error"]["code"].as_str()),
            (400, Some("mode_not_asked")),
            "{body}: {v}"
        );
    }
    assert!(gc.worktrees().is_empty(), "{:?}", gc.worktrees());

    row_with("read-only");
    let (status, row) = start_package(&world, &gc, addr, by_folder);
    assert_eq!(status, 201, "{row}");
    assert_eq!(
        daemon_mode(&world, row["id"].as_str().expect("the id")),
        "read-only",
        "the project row's point: {row}"
    );
}

/// One project of two repos on one box: saved, read back, and a session in either is its own.
#[test]
fn a_project_of_two_repos_on_one_box_round_trips() {
    let _env = lock_env();
    let world = World::start("two-repos", vec![Script::Text("ok".into())]);
    expose(&world);
    let room = Coordinator::start("two-repos");
    let second = world.dir.path().join("Projects/second");
    std::fs::create_dir_all(&second).unwrap();
    let (one, two) = (world.worktree(), second.display().to_string());
    let store = Store::open(&world.store_path).expect("the store");
    store
        .put_session(&SessionRecord {
            id: "s-head-second".into(),
            title: Some("in the second repo".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: two.clone(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    store.set_remote_control("s-head-second", true).unwrap();
    let reg = registry(&world, "");
    let addr = start_server_full(&world, None, None, Some(room.socket()));
    let ask = |method: &str, path: &str, body: Option<Value>| {
        let body = body.map(|b| b.to_string());
        let (status, text) = call(addr, method, path, Some(TOKEN_A), body.as_deref());
        (
            status,
            serde_json::from_str::<Value>(&text).unwrap_or(Value::Null),
        )
    };

    let (status, v) = ask(
        "PUT",
        "/v1/projects/gone",
        Some(json!({ "repos": { "local": [one, "/nonexistent/gone"] } })),
    );
    assert_eq!(
        (status, v["error"]["code"].as_str()),
        (400, Some("unknown_folder")),
        "every repo is checked, not the first alone: {v}"
    );
    assert_eq!(std::fs::read_to_string(&reg).unwrap(), "");

    // `local` and this box's name are one box, so its repos are one list.
    let (status, put) = ask(
        "PUT",
        "/v1/projects/terminal",
        Some(json!({ "folders": { "local": one }, "repos": { "lab2x1": [one, two] } })),
    );
    assert_eq!(status, 201, "{put}");
    let (status, got) = ask("GET", "/v1/projects/terminal", None);
    assert_eq!(status, 200, "{got}");
    let (status, list) = ask("GET", "/v1/projects", None);
    assert_eq!(status, 200, "{list}");
    let listed = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "terminal")
        .expect("listed");
    for v in [&put, &got, listed] {
        assert_eq!(v["folders"], json!({ "lab2x1": one }), "{v}");
        assert_eq!(v["repos"], json!({ "lab2x1": [one, two] }), "{v}");
        assert_eq!(v["boxes"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!(v["boxes"][0]["repos"][1]["path"], two, "{v}");
    }
    assert_eq!(listed["sessions"], 2, "{listed}");
    for s in got["sessions"].as_array().unwrap() {
        assert_eq!(s["project"], "terminal", "{got}");
    }
    let rooms: Vec<Value> = [&one, &two]
        .iter()
        .map(|p| json!({"room": format!("project/{}", letibot_room::project_key(p)), "box": "lab2x1"}))
        .collect();
    assert_eq!(got["rooms"], json!(rooms), "{got}");

    // What a GET says is what a PUT takes.
    let (status, again) = ask(
        "PUT",
        "/v1/projects/copy",
        Some(json!({ "folders": got["folders"], "repos": got["repos"] })),
    );
    assert_eq!(status, 201, "{again}");
    assert_eq!(again["repos"], got["repos"], "{again}");
}
