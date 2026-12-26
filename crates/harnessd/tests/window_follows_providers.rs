//! R712 and what grew out of it: a `providers.toml` edit made while a session runs reaches its
//! NEXT ROUND. Two incidents, one seam.
//!
//! R712 (lab1x1, darwin): the operator raised the door's `window` from 131072 to 262144 under a
//! running session; the session kept planning against 131072 and hit the context wall at 113k
//! resident, and only a `/models` switch made it re-read the number. The rows already follow the
//! file (`settings_follow.rs`); the WALL must follow it too, in both directions: a raised window
//! stops a wall that is no longer there, a lowered one compacts as the wall already would.
//!
//! The second (lab1x1, xmg1): the door's `url` moved from a box to the local router two days after
//! a daemon started, and the session kept posting to the retired box. That is not a field of
//! `Config`, it is the client, so the follow has to build the client again - and the door leaving
//! the file altogether must NOT stop a session that is answering fine. These tests are the whole
//! door on one file stamp: address, key, window, the notice a removal owes the operator, and the
//! broken file that changes nothing. And the door's picture cap, which is the client's as its url
//! is: a `max_images` edited under a running session trims the next request.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::harness::HarnessError;
use letibot_harnessd::{Dialect, Harness, Parts, Voice};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::protocol::{Attachment, AttachmentKind};

/// Bytes one history row carries; the byte ledger counts a byte as a token.
const ROW_BYTES: usize = 96 * 1024;

/// The key the door file starts with, and the one a rotation edits it to. Fixtures, never a real
/// credential: a test that read the box's own `providers.toml` would be a test that can leak it.
const KEY_ONE: &str = "sk-test-one";
const KEY_TWO: &str = "sk-test-two";

/// A chat-completions door that answers anything, reports `usage.prompt_tokens` for the prompt it
/// was shown - one token to the byte - so a round MEASURES the ratio and the wall stops waiting
/// for one, and keeps what every request arrived with: which model it named and which key it was
/// authorized by. Those two are how a test reads WHICH door a round went to and WHAT it sent it.
struct Door {
    url: String,
    asks: Arc<AtomicU64>,
    /// The `Authorization` header of every request answered, oldest first.
    auths: Arc<Mutex<Vec<String>>>,
    /// The `model` field of every request body answered, oldest first.
    models: Arc<Mutex<Vec<String>>>,
    /// Per request answered, oldest first: the pictures it SENT, and the ones it named in place
    /// because the door's cap left them out.
    pictures: Arc<Mutex<Vec<(usize, usize)>>>,
}

impl Door {
    fn start() -> Arc<Door> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let door = Arc::new(Door {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            asks: Arc::new(AtomicU64::new(0)),
            auths: Arc::new(Mutex::new(Vec::new())),
            models: Arc::new(Mutex::new(Vec::new())),
            pictures: Arc::new(Mutex::new(Vec::new())),
        });
        let d = door.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let _ = answer(stream, &d);
            }
        });
        door
    }

    /// How many requests this door has answered. The whole point of the address tests: a request
    /// that reached THIS door did not reach the other one.
    fn asks(&self) -> u64 {
        self.asks.load(Ordering::SeqCst)
    }

    /// The `Authorization` header of every request it answered, oldest first.
    fn auths(&self) -> Vec<String> {
        self.auths.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The `model` each request carried, oldest first.
    fn models(&self) -> Vec<String> {
        self.models
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Per request, oldest first: the pictures it sent, and the ones it named in place.
    fn pictures(&self) -> Vec<(usize, usize)> {
        self.pictures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// `HOST:PORT` of this door's url - what the follow writes in its sentence, and what the
    /// running client's own `authority` answers.
    fn host(&self) -> String {
        self.url
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(&self.url)
            .split('/')
            .next()
            .unwrap_or(&self.url)
            .to_string()
    }
}

fn answer(mut stream: TcpStream, door: &Door) -> std::io::Result<()> {
    let (line, headers, body) = drain(&mut stream);
    if line.starts_with("GET ") {
        return stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    door.auths
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(authorization(&headers));
    door.models.lock().unwrap_or_else(|e| e.into_inner()).push(
        serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v.get("model").and_then(|m| m.as_str()).map(str::to_string))
            .unwrap_or_default(),
    );
    door.pictures
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(pictures(&body));
    let counted = prompt_tokens(&body);
    door.asks.fetch_add(1, Ordering::SeqCst);
    let sse = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"answered\"}}}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":{counted},\"completion_tokens\":1,\"total_tokens\":{}}}}}\n\n\
         data: [DONE]\n\n",
        counted + 1
    );
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{sse}",
        sse.len()
    )
    .and_then(|()| stream.flush())
}

/// Every word of every message and the tool schemas it carries, one token to the byte.
fn prompt_tokens(body: &str) -> u64 {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return body.len() as u64;
    };
    v.get("messages")
        .and_then(|m| m.as_array())
        .map(|msgs| {
            msgs.iter()
                .map(|m| match m.get("content") {
                    Some(serde_json::Value::String(s)) => s.len() as u64,
                    Some(serde_json::Value::Array(parts)) => parts
                        .iter()
                        .map(|p| {
                            p.get("text")
                                .and_then(|t| t.as_str())
                                .map(|t| t.len() as u64)
                                .unwrap_or(0)
                        })
                        .sum(),
                    _ => 0,
                })
                .sum::<u64>()
                + v.get("tools")
                    .map(|t| {
                        serde_json::to_string(t)
                            .map(|s| s.len() as u64)
                            .unwrap_or(0)
                    })
                    .unwrap_or(0)
        })
        .unwrap_or(0)
}

/// The pictures one request carried, and the ones it named in place: a sent picture is an
/// `image_url` part, and a dropped one is a text part saying so. A message whose every part is
/// text is one string on the wire, so a message that lost three pictures says so three times in
/// it, and the placeholders are counted rather than the messages.
fn pictures(body: &str) -> (usize, usize) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return (0, 0);
    };
    let (mut sent, mut named) = (0, 0);
    for m in v
        .get("messages")
        .and_then(|m| m.as_array())
        .into_iter()
        .flatten()
    {
        match m.get("content") {
            Some(serde_json::Value::String(s)) => {
                named += s.matches("dropped from context").count();
            }
            Some(serde_json::Value::Array(parts)) => {
                for p in parts {
                    match p.get("type").and_then(|t| t.as_str()) {
                        Some("image_url") => sent += 1,
                        Some("text")
                            if p.get("text")
                                .and_then(|t| t.as_str())
                                .is_some_and(|t| t.contains("dropped from context")) =>
                        {
                            named += 1
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    (sent, named)
}

/// One request: the request line, its header block, and the body its `Content-Length` names.
fn drain(stream: &mut TcpStream) -> (String, String, String) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 8192];
    let mut want: Option<usize> = None;
    loop {
        match stream.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if want.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let len = acc[..at]
                .split(|b| *b == b'\n')
                .find_map(|l| {
                    let l = String::from_utf8_lossy(l);
                    let (name, value) = l.split_once(':')?;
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
        if acc.len() > (1 << 22) {
            break;
        }
    }
    let text = String::from_utf8_lossy(&acc).into_owned();
    match text.find("\r\n\r\n") {
        Some(at) => (
            text[..at].lines().next().unwrap_or("").trim().to_string(),
            text[..at].to_string(),
            text[at + 4..].to_string(),
        ),
        None => (String::new(), String::new(), text),
    }
}

/// The `Authorization` header of a request as it arrived - what a rotated key is read off.
fn authorization(headers: &str) -> String {
    headers
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("authorization")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default()
}

struct TempDir(path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch(tag);
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self(path)
    }

    fn path(&self) -> &path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The `[provider.wfollow]` entry, as one file. `url`, `key`, `model` and `window` are the four
/// lines an edit can move; each test moves one of them and leaves the rest as the start wrote
/// them. The key is a fixture - this file never reads the box's own credential.
fn entry(url: &str, key: &str, model: &str, window: u64) -> String {
    format!(
        "# Written by crates/harnessd/tests/window_follows_providers.rs\n\
         [provider.wfollow]\nprotocol = \"chat-completions\"\nurl = \"{url}\"\n\
         key = \"{key}\"\nmodel = \"{model}\"\nwindow = {window}\n"
    )
}

/// The door file, with the window the operator's start read off it.
fn write_providers(file: &path::Path, door: &Door, window: u64) {
    write_file(file, &entry(&door.url, KEY_ONE, "w-model", window));
}

/// The same entry with a chosen key: what a rotation edits it to.
fn write_providers_key(file: &path::Path, door: &Door, window: u64, key: &str) {
    write_file(file, &entry(&door.url, key, "w-model", window));
}

/// The same entry with a chosen `model` line: what the door's default is edited to.
fn write_providers_model(file: &path::Path, door: &Door, window: u64, model: &str) {
    write_file(file, &entry(&door.url, KEY_ONE, model, window));
}

/// The same entry with the door's own picture cap: the `[provider.wfollow] max_images` line an
/// operator adds when the server behind the door starts refusing requests too rich in pictures.
/// `None` is the entry without the line, which is how every other test here writes it.
fn write_providers_cap(file: &path::Path, door: &Door, window: u64, max_images: Option<usize>) {
    let mut text = entry(&door.url, KEY_ONE, "w-model", window);
    if let Some(n) = max_images {
        text.push_str(&format!("max_images = {n}\n"));
    }
    write_file(file, &text);
}

fn write_file(file: &path::Path, text: &str) {
    std::fs::write(file, text).expect("providers.toml");
}

/// The warning rows a session was told under one code, oldest first: the visible half of a follow.
fn warnings(hub: &Hub, code: &str) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

/// The mtime a second edit leaves, whatever the clock's resolution.
fn touch_later(file: &path::Path) {
    let later = std::fs::metadata(file).unwrap().modified().unwrap() + Duration::from_secs(2);
    std::fs::OpenOptions::new()
        .write(true)
        .open(file)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(later))
        .unwrap();
}

/// A metered session started on the door: `window_at_start` is what the daemon's start
/// resolved from the file, and what the harness carries from then on - the state the
/// incident was written in.
fn opened(
    dir: &TempDir,
    door: &Door,
    session: &str,
    window_at_start: u64,
    auto_compact: bool,
) -> (Harness, Arc<Hub>) {
    let config = dir.path().join("config");
    std::fs::create_dir_all(config.join("letibot")).expect("the config dir");
    let providers = config.join("letibot/providers.toml");
    write_providers(&providers, door, window_at_start);
    // SAFETY: one test in this binary runs at a time (`ONE_AT_A_TIME`), and the value is
    // only ever read by this fixture's own door file.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };

    let mut cfg = Config::for_this_box(dir.path());
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.providers_file = Some(providers);
    cfg.provider = Some(ProviderConfig {
        name: "wfollow".into(),
        model: Some("w-model".into()),
        api_key: None,
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.auto_compact = auto_compact;
    // What the start resolved from the file above - the number the wall plans against.
    cfg.context_window = Some(window_at_start);
    cfg.store = Some(dir.path().join("sessions.db"));
    cfg.session_id = session.into();

    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let hub = Hub::new(&cfg.session_id);
    let h = Harness::open(&parts, cfg, hub.clone()).expect("the session must open");
    (h, hub)
}

/// A conversation of `rows` rows, each a system update the door answers.
fn history(h: &mut Harness, rows: usize, tag: &str) {
    for i in 0..rows {
        let mut text = format!("{tag} row {i}: ");
        text.push_str(&"h".repeat(ROW_BYTES - text.len()));
        h.system_update(&text)
            .expect("the history turn must answer");
    }
}

static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The incident, in the raising direction: the door's window is widened in the file under
/// a running session, and the number every wall decision reads is the file's on the very
/// next round - no `/models` switch. Then the lowering direction: the number moves down
/// too, and keeps the file's value when nothing moves.
#[test]
fn a_window_edited_in_providers_toml_is_the_number_the_next_round_plans_against() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-window-follow");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    // Compaction OFF: this test follows the NUMBER, not the fold it would trigger.
    let (mut h, _hub) = opened(&dir, &door, "r712-window-follow", 262_144, false);
    history(&mut h, 1, "warm");
    assert_eq!(
        h.config().context_window,
        Some(262_144),
        "the premise: the session carries the window its start read"
    );

    // The operator's edit, under the running daemon: the door's window doubled.
    write_providers(&providers, &door, 524_288);
    touch_later(&providers);
    history(&mut h, 1, "after the raise");
    assert_eq!(
        h.config().context_window,
        Some(524_288),
        "the round after the edit planned against the window the file says NOW"
    );

    // And the other way: a lowered window takes effect too.
    write_providers(&providers, &door, 131_072);
    touch_later(&providers);
    history(&mut h, 1, "after the lower");
    assert_eq!(
        h.config().context_window,
        Some(131_072),
        "a lowered window is as much the file's as a raised one"
    );

    // Nothing moved: the number stands, and no round invents another.
    history(&mut h, 1, "no edit");
    assert_eq!(h.config().context_window, Some(131_072));
}

/// The incident's cost, as behaviour: a conversation comfortably inside the window the
/// session started on is stopped at the wall the operator wrote AFTER that start, with
/// the new number named. Before the fix the turn answers - the wall is still the old one.
#[test]
fn a_window_lowered_under_a_running_session_stops_the_next_turn_at_the_new_wall() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-window-wall");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, _hub) = opened(&dir, &door, "r712-window-wall", 10_000_000, true);

    // A conversation of ~800 KB, asked while the door's window is wide enough for it.
    history(&mut h, 8, "grown");
    assert!(
        h.ledger_len() > 700_000,
        "the history must outgrow the window about to be written: {}",
        h.ledger_len()
    );
    assert_eq!(h.config().context_window, Some(10_000_000));

    // The operator narrows the door to well below the conversation, above its prefix.
    write_providers(&providers, &door, 600_000);
    touch_later(&providers);

    match h.system_update("one more, asked under the new window") {
        Err(HarnessError::ContextWall { window, .. }) => {
            assert_eq!(
                window, 600_000,
                "the wall the FILE says, not the one the session started on"
            );
        }
        Err(e) => panic!("the new wall was expected, got: {e}"),
        Ok(r) => panic!(
            "a turn past the window the file now says was SENT; the wall is still \
             the number read at start (answer {:?})",
            r.text
        ),
    }
    assert_eq!(h.config().context_window, Some(600_000));
}

/// The incident the widened follow is written for: the door's `url` moved in the file under a
/// running session - a box retired behind a local router - and the request AFTER the edit goes to
/// the address the file says now. Before the fix the client was built once at open, so the session
/// kept posting to the retired box for the rest of the daemon's life, re-prefilling there because
/// the server that pinned the prefix cache was no longer in the path, and nothing on the screen
/// said a word about it.
#[test]
fn a_url_edited_in_providers_toml_is_where_the_next_request_goes() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let retired = Door::start();
    let router = Door::start();
    let dir = TempDir::new("harnessd-url-follow");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, hub) = opened(&dir, &retired, "r712-url-follow", 262_144, false);
    history(&mut h, 1, "warm");
    assert_eq!(
        (retired.asks(), router.asks()),
        (1, 0),
        "the premise: the session started on the door the file pointed at then"
    );

    // The operator's edit, under the running daemon: the same entry, another box.
    write_providers(&providers, &router, 262_144);
    touch_later(&providers);
    history(&mut h, 1, "after the move");

    assert_eq!(
        router.asks(),
        1,
        "the round after the edit asked the door the file says NOW"
    );
    assert_eq!(
        retired.asks(),
        1,
        "and nothing went to the box the file no longer points at"
    );
    let said = warnings(&hub, "provider_door_moved");
    assert_eq!(said.len(), 1, "the move is said once, per edit: {said:?}");
    assert!(
        said[0].contains(&retired.host()) && said[0].contains(&router.host()),
        "both sides of the move are named: {}",
        said[0]
    );
    assert!(
        said[0].contains("re-prefill"),
        "and what the move costs: {}",
        said[0]
    );

    // A file that moves again is followed again; the first move is not said a second time.
    write_providers(&providers, &retired, 262_144);
    touch_later(&providers);
    history(&mut h, 1, "back again");
    assert_eq!(
        retired.asks(),
        2,
        "the door came back into the file, so the next request went back to it"
    );
    assert_eq!(
        warnings(&hub, "provider_door_moved").len(),
        2,
        "one notice per edit, which is what makes the last one the current state"
    );
}

/// A rotated key is a move an address comparison cannot see: the client holds the credential it was
/// built with, and a door that answers with a stale key answers with a refusal. The address, the
/// model and the window all stand, and the NEXT request carries the key the file says now - with
/// neither key written into a row the operator reads.
#[test]
fn a_rotated_key_in_the_file_is_the_key_the_next_request_carries() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-key-follow");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, hub) = opened(&dir, &door, "r712-key-follow", 262_144, false);
    history(&mut h, 1, "warm");
    assert_eq!(door.auths().len(), 1);
    assert!(
        door.auths()[0].contains(KEY_ONE),
        "the first request carried the key the file said then: {}",
        door.auths()[0]
    );

    write_providers_key(&providers, &door, 262_144, KEY_TWO);
    touch_later(&providers);
    history(&mut h, 1, "after the rotation");

    let auths = door.auths();
    assert_eq!(auths.len(), 2, "the door answered again: {auths:?}");
    assert!(
        auths[1].contains(KEY_TWO),
        "the request after the edit carried the key the file says NOW: {}",
        auths[1]
    );
    let said = warnings(&hub, "provider_door_moved");
    assert_eq!(said.len(), 1, "the rotation is said once: {said:?}");
    assert!(said[0].contains("key"), "and says what moved: {}", said[0]);
    // The warning names what moved, never what it moved to: no row the operator reads carries a key.
    for row in hub.retained() {
        let text = serde_json::to_string(&row.event).unwrap_or_default();
        assert!(
            !text.contains(KEY_ONE) && !text.contains(KEY_TWO),
            "a key reached a row: {text}"
        );
    }
}

/// A door the file no longer names is not a reason to stop a conversation that is answering fine:
/// the client keeps the endpoint it resolved, and the operator is told ONCE per edit with the verb
/// that ends it. The alternatives this refuses are both worse: a session that cannot answer because
/// a section was deleted, and a session that silently moves onto a built-in door of the same name.
#[test]
fn a_provider_removed_from_the_file_keeps_the_endpoint_and_says_so_once() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-gone");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, hub) = opened(&dir, &door, "r712-gone", 262_144, false);
    history(&mut h, 1, "warm");
    assert_eq!(door.asks(), 1);

    // The operator deletes the entry. Nothing in the file describes this door now.
    std::fs::write(&providers, "# the entry went with the box it named\n").expect("providers.toml");
    touch_later(&providers);
    let reply = h
        .system_update("asked after the entry was deleted")
        .expect("a door gone from the file does not stop a conversation that is answering");
    assert!(!reply.text.is_empty());
    assert_eq!(door.asks(), 2, "the client kept the endpoint it resolved");
    assert_eq!(
        h.config().context_window,
        Some(262_144),
        "and so did the window the conversation is planned against"
    );

    let said = warnings(&hub, "provider_gone_from_file");
    assert_eq!(said.len(), 1, "said once per edit: {said:?}");
    assert!(
        said[0].contains("wfollow"),
        "the door is named: {}",
        said[0]
    );
    assert!(
        said[0].contains(&door.host()),
        "the endpoint it is keeping is named: {}",
        said[0]
    );
    assert!(
        said[0].contains("/models"),
        "and the verb that ends it: {}",
        said[0]
    );

    // Once, not once per round - and no move was claimed.
    history(&mut h, 1, "still gone");
    assert_eq!(
        warnings(&hub, "provider_gone_from_file").len(),
        1,
        "the same file edit is not repeated at every round"
    );
    assert!(
        warnings(&hub, "provider_door_moved").is_empty(),
        "nothing moved: the door is simply gone from the file"
    );
}

/// A file that will not parse is the operator's to fix, not the daemon's to act on: the door, the
/// key and the window stay exactly as the last whole file described them, the reason is said once,
/// and the fixed file is followed like any other edit. Neither half of a broken edit is acted on -
/// not a half-written url, not a half-written window.
#[test]
fn a_providers_file_that_will_not_parse_keeps_the_door_and_says_so_once() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let retired = Door::start();
    let router = Door::start();
    let dir = TempDir::new("harnessd-broken-file");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, hub) = opened(&dir, &retired, "r712-broken", 262_144, false);
    history(&mut h, 1, "warm");

    // Half an edit: the new address AND a new window, in a file that is not TOML.
    std::fs::write(
        &providers,
        format!("[provider.wfollow\nurl = \"{}\"\nwindow = 7\n", router.url),
    )
    .expect("providers.toml");
    touch_later(&providers);
    history(&mut h, 1, "asked under a broken file");

    assert_eq!(
        retired.asks(),
        2,
        "the door the last whole file described is the door that answers"
    );
    assert_eq!(router.asks(), 0, "a half-written url is not a door");
    assert_eq!(
        h.config().context_window,
        Some(262_144),
        "nor is a half-written window"
    );
    let said = warnings(&hub, "providers_file_refused");
    assert_eq!(said.len(), 1, "said once per edit: {said:?}");
    assert!(
        said[0].contains("providers.toml"),
        "the file the operator should open is named: {}",
        said[0]
    );

    // Fixed, and the whole file is followed: the address AND the window the broken edit was reaching
    // for, from one edit and one notice each.
    write_providers(&providers, &router, 524_288);
    touch_later(&providers);
    history(&mut h, 1, "after the fix");
    assert_eq!(
        router.asks(),
        1,
        "the fixed file's door is where the request goes"
    );
    assert_eq!(h.config().context_window, Some(524_288));
    assert_eq!(warnings(&hub, "providers_file_refused").len(), 1);
}

/// The boundary the follow does NOT cross: a door's `model` line is its default for a session that
/// named none, and a running conversation's model is its own - it is in its row, in the head's
/// header, and it is what a reseat and a fold are planned around. Moving which model answers a live
/// conversation is `/models`'s act, with its window and seat checks; an edit to a default is not.
#[test]
fn a_moved_default_model_does_not_move_the_running_conversation() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-model-default");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, hub) = opened(&dir, &door, "r712-model", 262_144, false);
    history(&mut h, 1, "warm");

    write_providers_model(&providers, &door, 262_144, "w-other");
    touch_later(&providers);
    history(&mut h, 1, "after the door's default moved");

    assert_eq!(
        door.models(),
        vec!["w-model", "w-model"],
        "the conversation stayed on the model it was on; the file's default is for a session that named none"
    );
    assert!(
        warnings(&hub, "provider_door_moved").is_empty(),
        "nothing the client holds moved, so nothing was rebuilt"
    );
}

/// One prompt with `chips` attached, in the operator's own voice. The door answers in one round, so
/// one call is one request.
fn ask_with(h: &mut Harness, chips: &[Attachment], text: &str) {
    h.submit_with_context_from(text, chips, None, &Voice::Operator(None), Vec::new())
        .expect("the turn answers");
}

/// A door's `max_images` is the client's as its url is: `build_provider` folds the file's number
/// into the client at open, and no client says it afterwards. So a cap written under a running
/// session reached nothing until a `/models` switch, and the session kept sending every picture,
/// to be refused again. The request after the edit carries the newest pictures to the file's number
/// and names the rest in place; a raised cap is followed the same way, and dropping the line drops
/// the cap.
#[test]
fn a_picture_cap_edited_in_providers_toml_trims_the_next_request() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-cap-follow");
    let providers = dir
        .path()
        .join("config/letibot/providers.toml")
        .to_path_buf();
    let (mut h, hub) = opened(&dir, &door, "r712-cap-follow", 262_144, false);

    // Three real pictures, chipped into every prompt below. The file caps none, so all are sent.
    let shots = dir.path().join("shots");
    std::fs::create_dir_all(&shots).expect("the pictures' directory");
    let chips: Vec<Attachment> = (0..3)
        .map(|i| {
            let path = shots.join(format!("shot-{i}.png"));
            std::fs::write(&path, letibot_transcript::testing::png(8 + i, 8)).expect("a picture");
            Attachment {
                kind: AttachmentKind::Image,
                path: path.display().to_string(),
                media_type: "image/png".into(),
                bytes_len: std::fs::metadata(&path).unwrap().len(),
                name: format!("shot-{i}.png"),
            }
        })
        .collect();
    ask_with(&mut h, &chips, "three pictures, and no cap");
    assert_eq!(
        door.pictures(),
        vec![(3, 0)],
        "the premise: with no cap in the file, every picture is sent"
    );

    // The operator's edit, under the running daemon: the door's own cap, at one picture.
    write_providers_cap(&providers, &door, 262_144, Some(1));
    touch_later(&providers);
    ask_with(&mut h, &chips, "three more, under a cap of one");
    assert_eq!(
        door.pictures(),
        vec![(3, 0), (1, 5)],
        "the request after the edit carries the file's ONE newest picture and names the other five \
         in place"
    );
    let said = warnings(&hub, "provider_door_moved");
    assert_eq!(
        said.len(),
        1,
        "the cap's move is said once, per edit: {said:?}"
    );
    assert!(
        said[0].contains("its picture cap moved: none -> 1"),
        "and names both numbers: {}",
        said[0]
    );

    // Widened, and followed the same way: two a request now.
    write_providers_cap(&providers, &door, 262_144, Some(2));
    touch_later(&providers);
    ask_with(&mut h, &chips, "and three more, under two");
    assert_eq!(
        door.pictures(),
        vec![(3, 0), (1, 5), (2, 7)],
        "a raised cap is as much the file's as a lowered one"
    );

    // The line dropped: the cap goes with it, and nothing is named in place anymore.
    write_providers_cap(&providers, &door, 262_144, None);
    touch_later(&providers);
    ask_with(&mut h, &chips, "and three more, uncapped again");
    assert_eq!(
        door.pictures(),
        vec![(3, 0), (1, 5), (2, 7), (12, 0)],
        "the door says nothing now, so every picture goes"
    );
    assert_eq!(
        warnings(&hub, "provider_door_moved").len(),
        3,
        "one notice per edit, which is what makes the last one the current state"
    );

    // And once per edit, not once per round: the same file is not said again.
    ask_with(&mut h, &chips, "three more, no edit");
    assert_eq!(
        door.pictures(),
        vec![(3, 0), (1, 5), (2, 7), (12, 0), (15, 0)],
        "an unmoved file changes nothing"
    );
    assert_eq!(
        warnings(&hub, "provider_door_moved").len(),
        3,
        "and says nothing"
    );
}
