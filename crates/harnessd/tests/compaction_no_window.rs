//! R705: `/compact` on a METERED session with no context window known. `fold_budget` is
//! `u64::MAX` without a planning window, so the plan fits any door and the first ask is the
//! whole conversation - more than a vendor door can read, whatever its real window is, and the
//! bill is not where to go learning it. The attempt is refused before the door sees a byte, and
//! the refusal says what would bound it. (The daemon's own server keeps the old path: there the
//! server answers with its own `n_ctx` and R560's refusal-replan sizes the next ask by them.)

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;

/// The record the door answers a summary turn with - here to prove the door WOULD have answered,
/// had the fold asked.
const SUMMARY: &str = "## Objective\n- fold a conversation no window bounds\n\
                      ## Work State\n- the attempt was refused before the ask\n";

/// Bytes one history row carries; the byte ledger counts a byte as a token.
const ROW_BYTES: usize = 96 * 1024;

/// A door with an `n_ctx` it refuses anything past - the narrow door the session is about to be
/// asked to fold into. It counts one token to the byte, as this box's byte ledger does.
struct Door {
    url: String,
    n_ctx: Arc<AtomicU64>,
    asked: Arc<Mutex<Vec<u64>>>,
}

impl Door {
    fn start() -> Arc<Door> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let door = Arc::new(Door {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            n_ctx: Arc::new(AtomicU64::new(10_000_000)),
            asked: Arc::new(Mutex::new(Vec::new())),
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

    fn clear_asks(&self) {
        self.asked.lock().unwrap().clear();
    }

    fn asked(&self) -> Vec<u64> {
        self.asked.lock().unwrap().clone()
    }
}

/// What the door was asked, and what it answered. A `GET` is the daemon asking about the door,
/// not a round: refused quietly, not counted.
fn answer(mut stream: TcpStream, door: &Door) -> std::io::Result<()> {
    let (line, body) = drain(&mut stream);
    if line.starts_with("GET ") {
        return stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    let counted = prompt_tokens(&body);
    door.asked.lock().unwrap().push(counted);
    let limit = door.n_ctx.load(Ordering::SeqCst);
    if counted > limit {
        let body = format!(
            r#"{{"error":{{"code":400,"message":"request ({counted} tokens) exceeds the available context size ({limit} tokens), try increasing it","type":"exceed_context_size_error","n_prompt_tokens":{counted},"n_ctx":{limit}}}}}"#
        );
        return write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
        .and_then(|()| stream.flush());
    }
    let mut sse = String::new();
    for line in SUMMARY.lines() {
        sse.push_str(&format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":{}}}}}]}}\n\n",
            serde_json::Value::String(format!("{line}\n"))
        ));
    }
    sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
    sse.push_str("data: [DONE]\n\n");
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

/// A metered session with NO context window: neither the catalogue, the flag, nor the door file
/// names one - the state the refusal tells the operator to fix.
fn opened_no_window(dir: &TempDir, door: &Door, session: &str) -> (Harness, Arc<Hub>) {
    let config = dir.path().join("config");
    std::fs::create_dir_all(config.join("letibot")).expect("the config dir");
    std::fs::write(
        config.join("letibot/providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/compaction_no_window.rs\n[provider.windowless]\nprotocol = \"chat-completions\"\nurl = \"{}\"\nkey = \"sk-test\"\nmodel = \"windowless-model\"\n",
            door.url
        ),
    )
    .expect("providers.toml");
    // SAFETY: one test in this binary runs at a time (`ONE_AT_A_TIME`), and the value is only
    // ever read by this fixture's own door.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &config) };

    let mut cfg = Config::for_this_box(dir.path());
    cfg.dialect = Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "windowless".into(),
        model: Some("windowless-model".into()),
        api_key: None,
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.auto_compact = false;
    // The hole: no window anywhere - not the catalogue's, not the flag's, not the door file's.
    cfg.context_window = None;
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

fn said(hub: &Hub, code: &str) -> Option<String> {
    hub.retained().iter().find_map(|e| match &e.event {
        SessionEvent::Warning {
            code: c, detail, ..
        } if c == code => Some(detail.clone()),
        _ => None,
    })
}

static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `/compact` where no window is known: nothing is attempted, the door is never asked, and the
/// refusal says what would bound the plan. Today the fold plans against `u64::MAX` and asks the
/// 20 000-token door for the whole ~300 000-token conversation first.
#[test]
fn a_fold_with_no_window_known_is_not_attempted_and_asks_the_door_nothing() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-compaction-no-window");
    let (mut h, hub) = opened_no_window(&dir, &door, "r705-compact-no-window");

    // Conversation well past the window the door is about to name, asked while the door is wide
    // enough to answer the history turns themselves.
    history(&mut h, 3, "grown");
    let resident = h.ledger_len() as u64;
    assert!(
        resident > 100_000,
        "the history must outgrow any small door by a wide margin: {resident}"
    );
    door.n_ctx.store(20_000, Ordering::SeqCst);
    door.clear_asks();

    let said_err = match h.compact() {
        Ok(_) => panic!("a fold planned against no window landed at {resident} tokens"),
        Err(e) => e.to_string(),
    };
    assert!(
        said_err.contains("window") && said_err.contains("not"),
        "the refusal says no window was known and nothing was attempted: {said_err}"
    );
    assert!(
        door.asked().is_empty(),
        "the fold asked a 20000-token door for {:#?} - more than its window, planned against \
         no window at all",
        door.asked()
    );
    // And it is a refusal said, not silence: no `compacting` progress row without an attempt.
    assert!(
        said(&hub, "compacting").is_none(),
        "the session said it was compacting, then asked nothing"
    );
}
