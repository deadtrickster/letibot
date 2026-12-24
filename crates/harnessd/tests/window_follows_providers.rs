//! R712: a `providers.toml` `window` edited while a session runs reaches its NEXT ROUND.
//! The incident (lab1x1, darwin): the operator raised the door's `window` from 131072 to
//! 262144 under a running session; the session kept planning against 131072 and hit the
//! context wall at 113k resident, and only a `/models` switch made it re-read the number.
//! The rows already follow the file (`settings_follow.rs`); the WALL must follow it too,
//! in both directions: a raised window stops a wall that is no longer there, a lowered one
//! compacts as the wall already would.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::harness::HarnessError;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::hub::Hub;

/// Bytes one history row carries; the byte ledger counts a byte as a token.
const ROW_BYTES: usize = 96 * 1024;

/// A chat-completions door that answers anything, and reports `usage.prompt_tokens` for
/// the prompt it was shown - one token to the byte - so a round MEASURES the ratio and
/// the wall stops waiting for one.
struct Door {
    url: String,
    asks: Arc<AtomicU64>,
}

impl Door {
    fn start() -> Arc<Door> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let door = Arc::new(Door {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            asks: Arc::new(AtomicU64::new(0)),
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
}

fn answer(mut stream: TcpStream, door: &Door) -> std::io::Result<()> {
    let (line, body) = drain(&mut stream);
    if line.starts_with("GET ") {
        return stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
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

/// One request: the request line and the body its `Content-Length` names.
fn drain(stream: &mut TcpStream) -> (String, String) {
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
            text[at + 4..].to_string(),
        ),
        None => (String::new(), text),
    }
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

/// The door file, with the window the operator's start read off it.
fn write_providers(file: &path::Path, door: &Door, window: u64) {
    std::fs::write(
        file,
        format!(
            "# Written by crates/harnessd/tests/window_follows_providers.rs\n\
             [provider.wfollow]\nprotocol = \"chat-completions\"\nurl = \"{}\"\n\
             key = \"sk-test\"\nmodel = \"w-model\"\nwindow = {window}\n",
            door.url
        ),
    )
    .expect("providers.toml");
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
