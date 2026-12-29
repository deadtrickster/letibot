//! A head-api as the fleet's hub. Two head-apis in this process: one over a real
//! daemon stands in for a remote box behind a loopback port, the other is the hub with no
//! sessions of its own. Lists merge with a `box`, session routes proxy, a down box keeps its last
//! list as stopped and unreachable, and a prompt to it is `503 box_unreachable`.

#[path = "support/world_scripted.rs"]
mod world;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_bridge::head_api;
use letibot_bridge::head_api::hub::{BoxDef, Hub};
use letibot_tokencore::store::{SessionRecord, Store};
use serde_json::{Value, json};
use world::{Script, World};

static ENV: Mutex<()> = Mutex::new(());

const BOX: &str = "testbox";
const HUB: &str = "hubbox";
const TOKEN_A: &str = "tok-alice-hub-not-a-real-one";
const TOKEN_B: &str = "tok-phone-hub-not-a-real-one";
const TOKEN_LINK: &str = "tok-hub-link-not-a-real-one";
const SENTINEL: &str = "SENTINEL-hub-hunter2-4f3c";

fn private_file(path: &std::path::Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

struct Serving(Arc<head_api::Server>, SocketAddr);

impl Drop for Serving {
    fn drop(&mut self) {
        self.0.stop(self.1);
    }
}

fn serve(server: head_api::Server) -> (SocketAddr, Serving) {
    let server = Arc::new(server);
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let addr = listener.local_addr().unwrap();
    let serving = Serving(server.clone(), addr);
    std::thread::spawn(move || head_api::serve(listener, server));
    (addr, serving)
}

/// The remote box's head-api over `world`, holding only the hub's link token as its owner.
fn start_box(world: &World) -> (SocketAddr, Serving) {
    let _ = letibot_bridge::exe_stamp::refuse_if_replaced();
    let path = world.dir.path().join("box-tokens");
    private_file(
        &path,
        &format!("librechat:hub-{HUB} {TOKEN_LINK} 2026-12-25 owner\n"),
    );
    serve(
        head_api::Server::new(
            head_api::read_tokens(&path).unwrap(),
            world.store_path.clone(),
            world.rundir.clone(),
            BOX.into(),
        )
        .with_projects_file(Some(world.dir.path().join("projects.toml"))),
    )
}

/// The hub: no store of its own, the box at `box_addr`, and the users' tokens.
fn start_hub(world: &World, box_addr: SocketAddr) -> (SocketAddr, Serving) {
    let dir = world.dir.path().join("hub");
    std::fs::create_dir_all(&dir).unwrap();
    let users = dir.join("tokens");
    private_file(
        &users,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B} sessions=*\n"),
    );
    let link = dir.join("testbox.token");
    private_file(&link, &format!("{TOKEN_LINK}\n"));
    let hub = Hub::new(vec![BoxDef {
        name: BOX.into(),
        addr: box_addr.to_string(),
        token_file: link,
    }]);
    serve(
        head_api::Server::new(
            head_api::read_tokens(&users).unwrap(),
            dir.join("no-store"),
            dir.join("no-run"),
            HUB.into(),
        )
        .with_hub(Some(hub)),
    )
}

fn expose(world: &World) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while Store::open(&world.store_path)
        .ok()
        .and_then(|s| s.session(&world.session).ok().flatten())
        .is_none()
    {
        assert!(std::time::Instant::now() < deadline, "no session row");
        std::thread::sleep(Duration::from_millis(25));
    }
    Store::open(&world.store_path)
        .unwrap()
        .set_remote_control(&world.session, true)
        .unwrap();
}

fn model_id(world: &World) -> String {
    format!(
        "{}@{BOX}",
        letibot_sessionlog::registry::short_id(&world.session)
    )
}

fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&str>,
) -> (u16, String) {
    let mut s = TcpStream::connect(addr).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {token}\r\n"
    );
    if let Some(b) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            b.len()
        ));
    }
    head.push_str("\r\n");
    s.write_all(head.as_bytes()).unwrap();
    if let Some(b) = body {
        s.write_all(b.as_bytes()).unwrap();
    }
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

fn json_of(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

fn chat(addr: SocketAddr, model: &str, text: &str, stream: bool) -> (u16, String) {
    let body = json!({
        "model": model,
        "stream": stream,
        "messages": [{"role": "user", "content": text}],
    })
    .to_string();
    call(addr, "POST", "/v1/chat/completions", TOKEN_A, Some(&body))
}

fn error_code(body: &str) -> String {
    json_of(body)["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

#[test]
fn the_hub_lists_drives_and_survives_a_remote_box() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let world = World::start(
        "hub",
        vec![
            Script::Text("hub-one-shot-marker".into()),
            Script::Text("hub-stream-marker".into()),
        ],
    );
    expose(&world);
    let (box_addr, box_serving) = start_box(&world);
    let (hub_addr, _hub_serving) = start_hub(&world, box_addr);
    let model = model_id(&world);

    // Lists merge: the box's row carries `box`, and nothing marks it down.
    let (status, body) = call(hub_addr, "GET", "/v1/models", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    let v = json_of(&body);
    let row = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == world.session.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("the box's session is listed: {body}"));
    assert_eq!(row["id"], model.as_str(), "{body}");
    assert_eq!(row["box"], BOX, "{body}");
    assert_eq!(row["state"], "running", "{body}");
    assert!(row.get("reachable").is_none(), "{body}");

    let (status, body) = call(hub_addr, "GET", "/v1/sessions", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    let sessions = json_of(&body)["sessions"].as_array().cloned().unwrap();
    let row = sessions
        .iter()
        .find(|r| r["id"] == world.session.as_str())
        .unwrap_or_else(|| panic!("the box's session is in the panel: {body}"));
    assert_eq!(row["box"], BOX, "{body}");

    // The panel is the owner's on the hub as on the box.
    let (status, body) = call(hub_addr, "GET", "/v1/sessions", TOKEN_B, None);
    assert_eq!(status, 403, "{body}");

    // A completion goes to the box and comes back unchanged, one JSON and one SSE stream.
    let (status, body) = chat(hub_addr, &model, "say hi", false);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        json_of(&body)["choices"][0]["message"]["content"],
        "hub-one-shot-marker",
        "{body}"
    );
    let (status, body) = chat(hub_addr, &model, "again", true);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("hub-stream-marker"), "{body}");
    assert!(body.trim_end().ends_with("data: [DONE]"), "{body}");

    // The same completion from the non-owner line: refused here, and the box is never asked.
    let n = world.fake.requests().len();
    let ask = json!({
        "model": model,
        "stream": false,
        "messages": [{"role": "user", "content": "from the phone"}],
    })
    .to_string();
    let (status, body) = call(
        hub_addr,
        "POST",
        "/v1/chat/completions",
        TOKEN_B,
        Some(&ask),
    );
    assert_eq!(status, 403, "{body}");
    assert_eq!(error_code(&body), "not_owner", "{body}");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(world.fake.requests().len(), n, "the box never saw it");

    // History by model id and by bare session id (the index), the same answer as the box's own.
    let path = format!("/v1/sessions/{model}/history");
    let (status, via_hub) = call(hub_addr, "GET", &path, TOKEN_A, None);
    assert_eq!(status, 200, "{via_hub}");
    assert!(via_hub.contains("hub-one-shot-marker"), "{via_hub}");
    let (_, direct) = call(box_addr, "GET", &path, TOKEN_LINK, None);
    assert_eq!(json_of(&via_hub)["items"], json_of(&direct)["items"]);
    let by_id = format!("/v1/sessions/{}/history", world.session);
    let (status, body) = call(hub_addr, "GET", &by_id, TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("hub-one-shot-marker"), "{body}");
    let (status, body) = call(hub_addr, "GET", &path, TOKEN_B, None);
    assert_eq!(status, 403, "{body}");

    // Stop and wake reach the box: nothing runs, the session is live.
    let (status, body) = call(
        hub_addr,
        "POST",
        &format!("/v1/sessions/{model}/interrupt"),
        TOKEN_B,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(json_of(&body)["interrupting"], false, "{body}");
    let (status, body) = call(
        hub_addr,
        "POST",
        &format!("/v1/sessions/{}/wake", world.session),
        TOKEN_A,
        Some("{}"),
    );
    let (direct_status, _) = call(
        box_addr,
        "POST",
        &format!("/v1/sessions/{}/wake", world.session),
        TOKEN_LINK,
        Some("{}"),
    );
    assert_eq!(status, direct_status, "{body}");

    // A secret card: the dock lists it through the hub and the answer reaches the asker.
    let want = letibot_sessionlog::vault::SecretWant {
        prompt: "[sudo] password for dead: ".into(),
        command: "sudo true".into(),
        ..Default::default()
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let (req_id, rx) = world
        .registry
        .get(&world.session)
        .expect("the hub")
        .request_secret(&want, now + 60_000);
    let (status, body) = call(
        hub_addr,
        "GET",
        &format!("/v1/cards?model={model}"),
        TOKEN_A,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(&req_id), "{body}");
    let answer = json!({ "model": model, "req_id": req_id, "value": SENTINEL }).to_string();
    let (status, body) = call(hub_addr, "POST", "/v1/cards/secret", TOKEN_A, Some(&answer));
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains(SENTINEL), "{body}");
    let got = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the asker hears")
        .expect("a value, not a refusal");
    assert_eq!(got.0, SENTINEL);

    // The box goes away: its rows stay, stopped and unreachable, and a prompt is refused.
    drop(box_serving);
    let (status, body) = call(hub_addr, "GET", "/v1/models", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    let v = json_of(&body);
    let row = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == world.session.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("the down box's session is still listed: {body}"));
    assert_eq!(row["state"], "stopped", "{body}");
    assert_eq!(row["reachable"], false, "{body}");
    assert_eq!(row["box"], BOX, "{body}");
    let (status, body) = call(hub_addr, "GET", "/v1/sessions", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    let sessions = json_of(&body)["sessions"].as_array().cloned().unwrap();
    let row = sessions
        .iter()
        .find(|r| r["id"] == world.session.as_str())
        .unwrap_or_else(|| panic!("the down box's panel row stays: {body}"));
    assert_eq!(row["reachable"], false, "{body}");
    assert_eq!(row["state"], "stopped", "{body}");

    let (status, body) = chat(hub_addr, &model, "are you there", true);
    assert_eq!(status, 503, "{body}");
    assert_eq!(error_code(&body), "box_unreachable", "{body}");
    assert!(body.contains(BOX), "{body}");
    let n = world.fake.requests().len();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        world.fake.requests().len(),
        n,
        "the prompt never reached the box"
    );
}

/// A stand-in box: records the request line of everything the hub sends it and answers every
/// request with the same body, so a test can name exactly which requests reached it.
struct StubBox {
    addr: SocketAddr,
    lines: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for StubBox {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

impl StubBox {
    fn open(answer: &str) -> StubBox {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let addr = listener.local_addr().unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (rec, stopped, payload) = (lines.clone(), stop.clone(), answer.to_string());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopped.load(Ordering::SeqCst) {
                    return;
                }
                let _ = stub_one_request(
                    stream.try_clone().expect("clone the socket"),
                    &rec,
                    &payload,
                );
            }
        });
        StubBox { addr, lines, stop }
    }

    /// The request lines the box was sent, in order.
    fn seen(&self) -> Vec<String> {
        self.lines.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// Read one request, record its request line, then answer it with `payload`.
fn stub_one_request(
    mut s: TcpStream,
    rec: &Mutex<Vec<String>>,
    payload: &str,
) -> std::io::Result<()> {
    let mut head: Vec<u8> = Vec::new();
    let mut one = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut one)? == 0 {
            break;
        }
        head.push(one[0]);
    }
    let text = String::from_utf8_lossy(&head).to_string();
    let line = text.lines().next().unwrap_or_default().to_string();
    let mut left: usize = text
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
        .and_then(|l| l.split_once(':'))
        .and_then(|(_, v)| v.trim().parse().ok())
        .unwrap_or(0);
    let mut buf = [0u8; 4096];
    while left > 0 {
        let n = s.read(&mut buf)?;
        if n == 0 {
            break;
        }
        left -= n;
    }
    rec.lock().unwrap_or_else(|e| e.into_inner()).push(line);
    let answer = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    s.write_all(answer.as_bytes())?;
    s.write_all(payload.as_bytes())
}

/// Only an owner's request is proxied. The link token a forward carries is the owner's line on
/// that box, so a non-owner's completion, card answer and secret card are refused here and must
/// never reach it. The Stop button stays open, as on the box, to any token that may chat.
#[test]
fn a_non_owner_gets_nothing_proxied_but_the_stop_button() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _ = letibot_bridge::exe_stamp::refuse_if_replaced();
    let dir = std::env::temp_dir().join(format!("hub-owner-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let users = dir.join("tokens");
    private_file(
        &users,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B} sessions=s-1@{BOX}\n"),
    );
    let link = dir.join("testbox.token");
    private_file(&link, &format!("{TOKEN_LINK}\n"));
    let stub = StubBox::open(r#"{"stub":"from-the-box"}"#);
    let hub = Hub::new(vec![BoxDef {
        name: BOX.into(),
        addr: stub.addr.to_string(),
        token_file: link,
    }]);
    let (addr, _serving) = serve(
        head_api::Server::new(
            head_api::read_tokens(&users).unwrap(),
            dir.join("no-store"),
            dir.join("no-run"),
            HUB.into(),
        )
        .with_hub(Some(hub)),
    );
    let model = format!("s-1@{BOX}");
    let chat_body = json!({
        "model": model,
        "stream": false,
        "messages": [{"role": "user", "content": "say hi"}],
    })
    .to_string();
    let answer_body = json!({ "model": model, "req_id": "r1", "choice": 1 }).to_string();
    let secret_body = json!({ "model": model, "req_id": "r1", "value": SENTINEL }).to_string();

    // The owner's three reach the box and come back as the box answered them.
    for (method, path, body) in [
        ("POST", "/v1/chat/completions", chat_body.as_str()),
        ("POST", "/v1/cards/answer", answer_body.as_str()),
        ("POST", "/v1/cards/secret", secret_body.as_str()),
    ] {
        let (status, got) = call(addr, method, path, TOKEN_A, Some(body));
        assert_eq!(status, 200, "{method} {path}: {got}");
        assert!(got.contains("from-the-box"), "{method} {path}: {got}");
    }

    // The same three from the non-owner, and its reading of the card list: refused by the hub.
    let refused = |method: &str, path: &str, body: Option<&str>| {
        let (status, got) = call(addr, method, path, TOKEN_B, body);
        assert_eq!(status, 403, "{method} {path}: {got}");
        assert_eq!(error_code(&got), "not_owner", "{method} {path}: {got}");
    };
    refused("POST", "/v1/chat/completions", Some(&chat_body));
    refused("POST", "/v1/cards/answer", Some(&answer_body));
    refused("POST", "/v1/cards/secret", Some(&secret_body));
    refused("GET", &format!("/v1/cards?model={model}"), None);

    // The Stop button follows the box's rule: any token that may chat may press it.
    let stop = format!("/v1/sessions/{model}/interrupt");
    let (status, got) = call(addr, "POST", &stop, TOKEN_B, None);
    assert_eq!(status, 200, "{got}");
    assert!(got.contains("from-the-box"), "{got}");
    // A session the line does not share is not proxied: the link token would reach it.
    let unshared = format!("/v1/sessions/s-9@{BOX}/interrupt");
    let (status, got) = call(addr, "POST", &unshared, TOKEN_B, None);
    assert_eq!(status, 404, "{got}");

    assert_eq!(
        stub.seen(),
        vec![
            "POST /v1/chat/completions HTTP/1.1".to_string(),
            "POST /v1/cards/answer HTTP/1.1".to_string(),
            "POST /v1/cards/secret HTTP/1.1".to_string(),
            format!("POST {stop} HTTP/1.1"),
        ],
        "only the owner's three and the non-owner's stop reached the box"
    );

    // A word the hub answers itself is untouched by the gate: the non-owner still gets the
    // route's own answer, not the hub's refusal.
    let local = json!({
        "model": format!("s-2@{HUB}"),
        "stream": false,
        "messages": [{"role": "user", "content": "hi"}],
    })
    .to_string();
    let (status, got) = call(addr, "POST", "/v1/chat/completions", TOKEN_B, Some(&local));
    assert_eq!(status, 404, "{got}");
    assert_eq!(stub.seen().len(), 4, "{:?}", stub.seen());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hub whose box list is `boxes`, each at its stub's address, over a store that holds one
/// session of its own: a row on disk and no daemon behind it, which is a session this box holds
/// all the same.
struct LocalHub {
    dir: std::path::PathBuf,
    addr: SocketAddr,
    local: String,
    /// Kept: dropping it stops the server.
    _serving: Serving,
}

impl Drop for LocalHub {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn hub_with_local(boxes: &[(&str, &StubBox)]) -> LocalHub {
    let _ = letibot_bridge::exe_stamp::refuse_if_replaced();
    let dir = std::env::temp_dir().join(format!("hub-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let users = dir.join("tokens");
    private_file(
        &users,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B}\n"),
    );
    let store = Store::open(&dir.join("store")).expect("the store");
    store
        .put_session(&SessionRecord {
            id: "s-hub-local".into(),
            title: Some("the hub's own".into()),
            model_id: "glm".into(),
            dialect_sha: String::new(),
            workspace_root: dir.join("work").to_string_lossy().into_owned(),
            owner: "operator".into(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .expect("the hub's own session row");
    store
        .set_remote_control("s-hub-local", true)
        .expect("remote control on");
    let defs: Vec<BoxDef> = boxes
        .iter()
        .map(|(name, stub)| {
            let link = dir.join(format!("{name}.token"));
            private_file(&link, &format!("{TOKEN_LINK}\n"));
            BoxDef {
                name: (*name).into(),
                addr: stub.addr.to_string(),
                token_file: link,
            }
        })
        .collect();
    let (addr, serving) = serve(
        head_api::Server::new(
            head_api::read_tokens(&users).unwrap(),
            dir.join("store"),
            dir.join("no-run"),
            HUB.into(),
        )
        .with_hub(Some(Hub::new(defs))),
    );
    LocalHub {
        dir,
        addr,
        local: "s-hub-local".into(),
        _serving: serving,
    }
}

/// A box's list that claims this hub's own session: by its session id, and by a model id on that
/// box. Whatever it says, the session is answered here and a secret for it is sent to no box.
#[test]
fn a_box_claiming_this_boxs_session_changes_no_route() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let stub = StubBox::open(
        r#"{"data":[{"id":"s-hub-local@testbox","session_id":"s-hub-local","state":"running"}],"stub":"from-the-box"}"#,
    );
    let hub = hub_with_local(&[(BOX, &stub)]);
    // The list is read, and the claim with it.
    let (status, body) = call(hub.addr, "GET", "/v1/models", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("s-hub-local"), "{body}");
    assert_eq!(
        stub.seen(),
        vec!["GET /v1/models HTTP/1.1".to_string()],
        "one list was asked of the box"
    );

    // Every route that names the session by id is answered by this box, not by the claimant.
    let history = format!("/v1/sessions/{}/history", hub.local);
    let (status, body) = call(hub.addr, "GET", &history, TOKEN_A, None);
    assert_ne!(status, 0, "{body}");
    assert!(!body.contains("from-the-box"), "the box answered: {body}");
    let (_status, body) = chat(hub.addr, &hub.local, "say hi", false);
    assert!(
        !body.contains("from-the-box"),
        "the box got the prompt: {body}"
    );
    let stop = format!("/v1/sessions/{}/interrupt", hub.local);
    let (_status, body) = call(hub.addr, "POST", &stop, TOKEN_B, None);
    assert!(
        !body.contains("from-the-box"),
        "the box got the stop: {body}"
    );

    // A secret card for it, with the claimant's suffix on the word, is refused by name: the value
    // is this box's to take and no box's to read.
    let secret = json!({
        "model": format!("{}@{BOX}", hub.local),
        "req_id": "r1",
        "value": SENTINEL,
    })
    .to_string();
    let (status, body) = call(hub.addr, "POST", "/v1/cards/secret", TOKEN_A, Some(&secret));
    assert_eq!(status, 404, "{body}");
    assert_eq!(error_code(&body), "no_session", "{body}");
    assert!(body.contains("a session of this box"), "{body}");
    assert!(!body.contains(SENTINEL), "{body}");

    assert_eq!(
        stub.seen(),
        vec!["GET /v1/models HTTP/1.1".to_string()],
        "nothing but the list reached the box"
    );
}

/// Two boxes list the same session. The first one keeps it: the second's claim is not obeyed for
/// a secret card, and the first's is.
#[test]
fn the_first_box_to_list_a_session_keeps_its_secret_card() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let list = r#"{"data":[{"id":"s-shared","session_id":"s-shared-full","state":"running"}],"stub":"from-the-box"}"#;
    let first = StubBox::open(list);
    let second = StubBox::open(list);
    let hub = hub_with_local(&[("first", &first), ("second", &second)]);
    let (status, body) = call(hub.addr, "GET", "/v1/models", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        first.seen(),
        vec!["GET /v1/models HTTP/1.1".to_string()],
        "the first box was asked for its list"
    );
    assert_eq!(
        second.seen(),
        vec!["GET /v1/models HTTP/1.1".to_string()],
        "the second box was asked for its list"
    );

    // By the bare session id the word is the first box's.
    let history = "/v1/sessions/s-shared/history";
    let (status, body) = call(hub.addr, "GET", history, TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("from-the-box"), "{body}");
    assert!(
        first
            .seen()
            .iter()
            .any(|l| l.starts_with("GET /v1/sessions/s-shared/history")),
        "{:?}",
        first.seen()
    );

    // The second box's suffix on a secret card is refused: the first claim stands.
    let secret = json!({
        "model": "s-shared@second",
        "req_id": "r1",
        "value": SENTINEL,
    })
    .to_string();
    let (status, body) = call(hub.addr, "POST", "/v1/cards/secret", TOKEN_A, Some(&secret));
    assert_eq!(status, 404, "{body}");
    assert_eq!(error_code(&body), "no_session", "{body}");
    assert!(body.contains("the first box that listed it"), "{body}");
    assert_eq!(
        second.seen(),
        vec!["GET /v1/models HTTP/1.1".to_string()],
        "the second box was sent no secret"
    );

    // The first box's suffix is the owner's own word.
    let own = json!({
        "model": "s-shared@first",
        "req_id": "r1",
        "value": SENTINEL,
    })
    .to_string();
    let (status, body) = call(hub.addr, "POST", "/v1/cards/secret", TOKEN_A, Some(&own));
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("from-the-box"), "{body}");
    assert!(
        first
            .seen()
            .iter()
            .any(|l| l.starts_with("POST /v1/cards/secret")),
        "{:?}",
        first.seen()
    );
}

/// A hub whose box was never reachable lists nothing for it and answers its own routes. The
/// Claude Code answer is pinned off, so "nothing" is nothing on a box that runs the engine as
/// much as on one that does not.
#[test]
fn a_box_that_never_answered_adds_nothing() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("hub-never-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let users = dir.join("tokens");
    private_file(&users, &format!("alice {TOKEN_A} 2026-12-21 owner\n"));
    let link = dir.join("link.token");
    private_file(&link, &format!("{TOKEN_LINK}\n"));
    // A port nothing listens on: bind one, read it, let it go.
    let dead = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let hub = Hub::new(vec![BoxDef {
        name: BOX.into(),
        addr: dead.to_string(),
        token_file: link,
    }]);
    let (addr, _serving) = serve(
        head_api::Server::new(
            head_api::read_tokens(&users).unwrap(),
            dir.join("no-store"),
            dir.join("no-run"),
            HUB.into(),
        )
        .with_hub(Some(hub))
        .with_claude_available(|| false),
    );
    let (status, body) = call(addr, "GET", "/v1/models", TOKEN_A, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(json_of(&body)["data"], json!([]), "{body}");
    let (status, body) = chat(addr, &format!("x@{BOX}"), "hi", false);
    assert_eq!(status, 503, "{body}");
    assert_eq!(error_code(&body), "box_unreachable", "{body}");
    let (status, body) = chat(addr, &format!("x@{HUB}"), "hi", false);
    assert_eq!(status, 404, "{body}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A hub in front of a stub box, with an owner and a non-owner token that shares `s-1` there.
fn stub_hub(tag: &str, stub: &StubBox) -> (SocketAddr, Serving, std::path::PathBuf) {
    let _ = letibot_bridge::exe_stamp::refuse_if_replaced();
    let dir = std::env::temp_dir().join(format!("hub-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let users = dir.join("tokens");
    private_file(
        &users,
        &format!("alice {TOKEN_A} 2026-12-21 owner\nphone {TOKEN_B} sessions=s-1@{BOX}\n"),
    );
    let link = dir.join("testbox.token");
    private_file(&link, &format!("{TOKEN_LINK}\n"));
    let hub = Hub::new(vec![BoxDef {
        name: BOX.into(),
        addr: stub.addr.to_string(),
        token_file: link,
    }]);
    let (addr, serving) = serve(
        head_api::Server::new(
            head_api::read_tokens(&users).unwrap(),
            dir.join("no-store"),
            dir.join("no-run"),
            HUB.into(),
        )
        .with_hub(Some(hub)),
    );
    (addr, serving, dir)
}

/// The non-owner's Stop exemption covers `POST` on a one-segment model only. Any other method,
/// a deeper path or an encoded `/` in the model is refused at the hub and never sent on.
#[test]
fn a_non_owner_stop_is_post_on_one_segment_only() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let stub = StubBox::open(r#"{"stub":"from-the-box"}"#);
    let (addr, _serving, dir) = stub_hub("stop-shape", &stub);
    for (method, path) in [
        ("GET", format!("/v1/sessions/s-1@{BOX}/interrupt")),
        ("DELETE", format!("/v1/sessions/s-1@{BOX}/interrupt")),
        ("POST", format!("/v1/sessions/s-1@{BOX}/deep/interrupt")),
        ("GET", format!("/v1/sessions/s-1@{BOX}/history/interrupt")),
        ("POST", format!("/v1/sessions/a%2Fb@{BOX}/interrupt")),
    ] {
        let (status, got) = call(addr, method, &path, TOKEN_B, None);
        assert_eq!(status, 403, "{method} {path}: {got}");
        assert_eq!(error_code(&got), "not_owner", "{method} {path}: {got}");
    }
    assert!(stub.seen().is_empty(), "{:?}", stub.seen());
    let stop = format!("/v1/sessions/s-1@{BOX}/interrupt");
    let (status, got) = call(addr, "POST", &stop, TOKEN_B, None);
    assert_eq!(status, 200, "{got}");
    assert_eq!(stub.seen(), vec![format!("POST {stop} HTTP/1.1")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Only an owner's listing or unknown word makes the hub ask every box. A non-owner gets this
/// box's own models and no `box` of any other, and its misses are answered here.
#[test]
fn a_non_owner_never_fans_out() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let stub = StubBox::open(r#"{"object":"list","data":[{"id":"s-9@testbox","created":1}]}"#);
    let (addr, _serving, dir) = stub_hub("fan-out", &stub);

    let (status, got) = call(addr, "GET", "/v1/models", TOKEN_B, None);
    assert_eq!(status, 200, "{got}");
    assert_eq!(json_of(&got)["data"], json!([]), "{got}");
    let unknown = json!({
        "model": "nobody-knows-this",
        "stream": false,
        "messages": [{"role": "user", "content": "hi"}],
    })
    .to_string();
    let (status, got) = call(
        addr,
        "POST",
        "/v1/chat/completions",
        TOKEN_B,
        Some(&unknown),
    );
    assert_eq!(status, 404, "{got}");
    let (status, got) = call(
        addr,
        "POST",
        "/v1/sessions/nobody-knows-this/interrupt",
        TOKEN_B,
        None,
    );
    assert_ne!(status, 200, "{got}");
    assert!(stub.seen().is_empty(), "{:?}", stub.seen());

    let (status, got) = call(addr, "GET", "/v1/models", TOKEN_A, None);
    assert_eq!(status, 200, "{got}");
    assert_eq!(json_of(&got)["data"][0]["box"], json!(BOX), "{got}");
    assert_eq!(stub.seen(), vec!["GET /v1/models HTTP/1.1".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}
