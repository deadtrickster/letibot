//! A move onto a door whose window is smaller than the conversation folds it to fit that door, and
//! the session goes on there. Every door is this file's own loopback listener named by the
//! fixture's own providers file; `~/.config/letibot/providers.toml` is never read.

use super::*;

const SUMMARY: &str = "## Objective\n- carry on after the move\n## Work State\n- folded to fit\n";

/// One history row, in bytes. The byte ledger and these doors count four bytes a token.
const ROW_BYTES: usize = 96 * 1024;

/// 35 rows of 24k tokens: about 840k tokens, the field's 833k.
const ROWS: usize = 35;

const WIDE: u64 = 2_000_000;
const NARROW: u64 = 500_000;
const WIDER: u64 = 4_000_000;

#[derive(Debug, Clone)]
struct Ask {
    counted: u64,
    summary: bool,
    refused: bool,
}

/// A door: its `n_ctx`, whether it answers at all, and every request it took.
struct Door {
    url: String,
    n_ctx: u64,
    down: Arc<AtomicBool>,
    asks: Arc<Mutex<Vec<Ask>>>,
}

impl Door {
    fn start(n_ctx: u64) -> Arc<Door> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let door = Arc::new(Door {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            n_ctx,
            down: Arc::new(AtomicBool::new(false)),
            asks: Arc::new(Mutex::new(Vec::new())),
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

    fn asks(&self) -> Vec<Ask> {
        self.asks.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn forget(&self) {
        self.asks.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn answer(mut stream: std::net::TcpStream, door: &Door) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 65536];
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
    }
    let text = String::from_utf8_lossy(&acc).into_owned();
    let Some(at) = text.find("\r\n\r\n") else {
        return Ok(());
    };
    let (head, body) = (&text[..at], &text[at + 4..]);
    if head.starts_with("GET ") {
        return stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    if door.down.load(Ordering::SeqCst) {
        let body = r#"{"error":{"message":"no healthy upstream","type":"server_error"}}"#;
        return write!(
            stream,
            "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    let value: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let counted = prompt_tokens(&value);
    let cap = value
        .get("max_tokens")
        .and_then(|m| m.as_u64())
        .unwrap_or(0);
    let summary = body.contains("Write the record in exactly these sections");
    let refused = counted + cap > door.n_ctx;
    door.asks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Ask {
            counted,
            summary,
            refused,
        });
    if refused {
        let said = format!(
            "This model's maximum context length is {} tokens. However, you requested {} \
             tokens ({counted} in the messages, {cap} in the completion). Please reduce the \
             length of the messages or completion.",
            door.n_ctx,
            counted + cap
        );
        let body = serde_json::json!({"error": {"message": said, "type": "invalid_request_error", "code": "context_length_exceeded"}}).to_string();
        return write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
    }
    let reply = if summary { SUMMARY } else { "ok\n" };
    let mut sse = String::new();
    for line in reply.lines() {
        let delta = serde_json::json!({"choices":[{"delta":{"content":format!("{line}\n")}}]});
        sse.push_str(&format!("data: {delta}\n\n"));
    }
    sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
    sse.push_str(&format!(
        "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":{counted},\"completion_tokens\":4}}}}\n\n"
    ));
    sse.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{sse}",
        sse.len()
    )
    .and_then(|()| stream.flush())
}

/// Every byte of every message and of the tool schemas, at four bytes a token.
fn prompt_tokens(v: &serde_json::Value) -> u64 {
    let messages: u64 = v
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|msgs| {
            msgs.iter()
                .map(|m| match m.get("content") {
                    Some(serde_json::Value::String(s)) => s.len() as u64,
                    Some(serde_json::Value::Array(parts)) => parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                        .map(|t| t.len() as u64)
                        .sum(),
                    _ => 0,
                })
                .sum()
        })
        .unwrap_or(0);
    let tools = v
        .get("tools")
        .and_then(|t| serde_json::to_string(t).ok())
        .map_or(0, |s| s.len() as u64);
    (messages + tools) / 4
}

/// Three doors: `wide` the session grew on, `narrow` smaller than the conversation, `wider` larger.
struct Doors {
    wide: Arc<Door>,
    narrow: Arc<Door>,
    wider: Arc<Door>,
}

impl Doors {
    fn start() -> Doors {
        Doors {
            wide: Door::start(WIDE),
            narrow: Door::start(NARROW),
            wider: Door::start(WIDER),
        }
    }

    fn providers(&self) -> String {
        let door = |name: &str, d: &Door| {
            format!(
                "[provider.{name}]\nprotocol = \"chat-completions\"\nurl = \"{}\"\nkey = \"k\"\n\
                 model = \"{name}-model\"\nwindow = {}\n\n",
                d.url, d.n_ctx
            )
        };
        format!(
            "# Written by crates/harnessd/src/harness/tests/switch_to_a_smaller_window.rs\n{}{}{}",
            door("wide", &self.wide),
            door("narrow", &self.narrow),
            door("wider", &self.wider)
        )
    }

    fn forget(&self) {
        self.wide.forget();
        self.narrow.forget();
        self.wider.forget();
    }
}

fn on(name: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(format!("{name}-model")),
        api_key: None,
        thinking: false,
    }
}

fn config(bx: &OwnBox, session: &str) -> Config {
    let mut cfg = Config::for_this_box(bx.workspace());
    cfg.session_id = session.into();
    at_always_ask(&mut cfg);
    cfg.providers_file = Some(bx.providers().to_path_buf());
    cfg.web_search = None;
    cfg.allow_bash = false;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.vocab_gguf = None;
    cfg.provider = Some(on("wide"));
    cfg.auto_compact = false;
    cfg.context_window = Some(WIDE);
    cfg.store = Some(bx.workspace().join("sessions.db"));
    cfg
}

fn row(i: usize) -> String {
    let mut text = format!("ROW-{i}: ");
    text.push_str(&"h".repeat(ROW_BYTES - text.len()));
    text
}

/// A session on `wide` holding about 840k tokens, every answer measuring wide's count.
fn grown(bx: &OwnBox, doors: &Doors, session: &str) -> Harness {
    let cfg = config(bx, session);
    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let mut h = Harness::open(&parts, cfg, Hub::new(session)).expect("the session opens");
    for i in 0..ROWS {
        h.system_update(&row(i))
            .expect("the history turn must answer");
    }
    let resident = h.measure_resident().tokens;
    assert!(
        resident > 800_000 && resident + crate::config::headroom_of(NARROW) > NARROW,
        "the conversation is over the narrow window: {resident}"
    );
    doors.forget();
    h
}

fn warned(h: &Harness, code: &str) -> Vec<String> {
    h.hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

fn summaries(d: &Door) -> Vec<Ask> {
    d.asks().into_iter().filter(|a| a.summary).collect()
}

/// After the move: on `narrow`, under 70% of its window, one `compacted` row, and a turn there
/// that answers.
fn moved_and_goes_on(h: &mut Harness, doors: &Doors) {
    assert_eq!(h.model_name(), "narrow/narrow-model");
    assert_eq!(h.config().context_window, Some(NARROW));
    let after = h.measure_resident().tokens;
    assert!(
        after * 10 < NARROW * 7,
        "the fold fits the narrow door with room: {after} of {NARROW}"
    );
    assert_eq!(
        warned(h, "compacted").len(),
        1,
        "the fold is one compaction row"
    );
    doors.narrow.forget();
    h.system_update("the next turn, on the narrow door")
        .expect("the turn after the move answers on the narrow door");
    let asks = doors.narrow.asks();
    assert!(
        asks.iter().any(|a| !a.summary && !a.refused),
        "the narrow door answered the turn: {asks:?}"
    );
    assert!(
        asks.iter().all(|a| a.counted <= NARROW),
        "nothing over its window was sent: {asks:?}"
    );
}

#[test]
fn a_switch_to_a_smaller_window_is_folded_by_the_old_door_and_goes_on() {
    let doors = Doors::start();
    let bx = OwnBox::reading("move-fold-old", &doors.providers());
    let mut h = grown(&bx, &doors, "s-move-fold-old");
    let line = h
        .set_provider(Some(on("narrow")))
        .unwrap_or_else(|e| panic!("the move is taken with a fold: {e}"));
    assert!(
        line.contains("wide/wide-model folded it first") && line.contains("->"),
        "the switch line says who folded and the sizes: {line}"
    );
    let wrote = summaries(&doors.wide);
    assert!(
        wrote.iter().any(|a| !a.refused),
        "the old door wrote the summary"
    );
    assert!(
        wrote.iter().all(|a| a.counted <= NARROW),
        "and was asked nothing the new window could not plan: {wrote:?}"
    );
    assert!(
        summaries(&doors.narrow).is_empty(),
        "the new door wrote nothing"
    );
    moved_and_goes_on(&mut h, &doors);
}

#[test]
fn a_switch_whose_old_door_is_down_is_folded_by_the_new_door_in_pieces() {
    let doors = Doors::start();
    let bx = OwnBox::reading("move-fold-new", &doors.providers());
    let mut h = grown(&bx, &doors, "s-move-fold-new");
    doors.wide.down.store(true, Ordering::SeqCst);
    let line = h
        .set_provider(Some(on("narrow")))
        .unwrap_or_else(|e| panic!("the move is taken with a fold on the new door: {e}"));
    assert!(
        line.contains("narrow/narrow-model folded it first"),
        "the switch line names the new door as the writer: {line}"
    );
    let wrote: Vec<Ask> = summaries(&doors.narrow)
        .into_iter()
        .filter(|a| !a.refused)
        .collect();
    assert!(
        wrote.len() >= 2,
        "the conversation is larger than the new window, so it is read in pieces: {wrote:?}"
    );
    moved_and_goes_on(&mut h, &doors);
}

#[test]
fn a_switch_with_no_door_to_fold_on_stays_where_it_is_and_says_why() {
    let doors = Doors::start();
    let bx = OwnBox::reading("move-fold-none", &doors.providers());
    let mut h = grown(&bx, &doors, "s-move-fold-none");
    doors.wide.down.store(true, Ordering::SeqCst);
    doors.narrow.down.store(true, Ordering::SeqCst);
    let said = match h.set_provider(Some(on("narrow"))) {
        Ok(line) => panic!("no door could fold it, and the move was made: {line}"),
        Err(e) => e.to_string(),
    };
    assert!(
        said.contains("holds about") && said.contains(&format!("window is {NARROW}")),
        "the refusal keeps both numbers: {said}"
    );
    assert!(
        said.contains("wide/wide-model") && said.contains("narrow/narrow-model"),
        "and names both doors that were tried: {said}"
    );
    assert_eq!(h.model_name(), "wide/wide-model", "the session stays");
    assert_eq!(h.config().context_window, Some(WIDE));
    assert!(warned(&h, "compacted").is_empty());
}

#[test]
fn a_fallback_onto_a_smaller_window_folds_on_the_door_it_moves_to() {
    let doors = Doors::start();
    let bx = OwnBox::reading("move-fold-fallback", &doors.providers());
    let mut h = grown(&bx, &doors, "s-move-fold-fallback");
    h.cfg.fallback = vec!["narrow/narrow-model".into()];
    let e = letibot_turn::HttpError::Status {
        code: 429,
        body: r#"{"error":{"message":"Too Many Requests","type":"rate_limit_error"}}"#.into(),
        retry_after: None,
    };
    let mut tried = Vec::new();
    let target = h
        .fall_back_from(&e, &mut tried)
        .expect("a smaller window is no reason to skip a fallback");
    assert!(h.take_the_fallbacks_move_now(&target), "the move is made");
    assert!(
        summaries(&doors.wide).is_empty(),
        "the door that refused does not write the fold"
    );
    assert!(
        summaries(&doors.narrow).iter().any(|a| !a.refused),
        "the door it moved to does"
    );
    moved_and_goes_on(&mut h, &doors);
}

#[test]
fn a_switch_to_a_bigger_window_does_not_fold() {
    let doors = Doors::start();
    let bx = OwnBox::reading("move-fold-bigger", &doors.providers());
    let mut h = grown(&bx, &doors, "s-move-fold-bigger");
    let line = h
        .set_provider(Some(on("wider")))
        .unwrap_or_else(|e| panic!("the wider door holds it: {e}"));
    assert!(!line.contains("folded"), "{line}");
    assert_eq!(h.model_name(), "wider/wider-model");
    assert_eq!(h.config().context_window, Some(WIDER));
    assert!(warned(&h, "compacted").is_empty());
    assert!(summaries(&doors.wide).is_empty() && summaries(&doors.wider).is_empty());
}

/// The operator's capability, through the daemon's slash door every head and `leticode_model`
/// send their `/models` line to.
#[test]
fn a_session_moves_onto_a_smaller_window_by_folding() {
    let doors = Doors::start();
    let bx = OwnBox::reading("move-fold-e2e", &doors.providers());
    let id = "s-move-fold-e2e";
    let cfg = config(&bx, id);
    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(id, "", crate::sessions::Sessions::wiring(&cfg))
        .expect("the session registers");
    let hub = registry.get(id).expect("the session's hub");
    let _head = hub.attach(
        "tui",
        "operator",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg, registry.clone())
        .expect("the session opens");
    for i in 0..ROWS {
        sessions
            .submit_operator(id, &row(i))
            .expect("the history turn answers");
    }
    doors.forget();
    let line = "models narrow/narrow-model turn-end";
    let reply = sessions.slash(id, line);
    assert!(
        reply.ok,
        "`{line}` moves the session: {}",
        reply.lines.join("\n")
    );
    let h = sessions.harness_of(id).expect("the session");
    assert_eq!(h.model_name(), "narrow/narrow-model");
    sessions
        .submit_operator(id, "the turn after the move")
        .expect("the turn after the move answers");
    let asks = doors.narrow.asks();
    assert!(
        asks.iter().any(|a| !a.summary && !a.refused),
        "the narrow door answered the turn after the move: {asks:?}"
    );
    drop(sessions);
    hub.close();
}
