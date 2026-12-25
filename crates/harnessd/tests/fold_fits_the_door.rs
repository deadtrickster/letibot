//! R560: a fold the door it asked refuses for length.
//!
//! A session that grew on a wide model and was switched to a narrow one carries the WIDE model's
//! measurement: `planning_window` converts the new window with the ratio the old model measured, so
//! the fold it plans is sized for a door that is no longer answering. The field case held 718528
//! tokens on a 1M model, moved to a 262144 one, and asked that door for 265432 - refused, `http
//! 400`, the same request six times, and the child stopped.
//!
//! The door answers such a request with two numbers of its own (`exceed_context_size_error`,
//! `n_prompt_tokens`, `n_ctx`). The fold's next plan is sized by them, and a fold that cannot be
//! sized is given up on inside a bound - never re-asked.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;

/// The record the door answers a summary turn with. The sections are what makes a row the harness
/// reads as a record rather than an answer.
const SUMMARY: &str = "## Objective\n- fold a conversation the new door cannot read\n\
                      ## Work State\n- the fold landed on the second window\n";

/// Bytes one history row carries. The byte ledger counts four of them as a token, which is what
/// makes the sizes below arithmetic rather than guesswork.
const ROW_BYTES: usize = 96 * 1024;

/// The door: an `n_ctx` it refuses anything past, a tokenizer that reads the same bytes its own
/// way, and the body shape it refuses with.
struct Door {
    url: String,
    n_ctx: Arc<AtomicU64>,
    /// How densely this door counts, in per-mille of the byte ledger's four-bytes-a-token. 1000 is
    /// the same text at the same size; 1600 is a model that spends 60% more tokens on it than the
    /// estimate did - which is what a switch to a different tokenizer is.
    per_mille: Arc<AtomicU64>,
    /// Whether the refusal carries `n_prompt_tokens` and `n_ctx`, as llama.cpp's does, or names
    /// nothing, as a thinner door's does.
    named: Arc<AtomicBool>,
    /// Whether the 400 is about length at all.
    other: Arc<AtomicBool>,
    /// Whether a successful completion carries `usage`, so the session measures this door's
    /// own count of the prompt rather than estimating it at four bytes a token.
    report_usage: Arc<AtomicBool>,
    /// Every request since the last `clear`, as the door counted it.
    asked: Arc<Mutex<Vec<u64>>>,
}

impl Door {
    fn start() -> Arc<Door> {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let door = Arc::new(Door {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            n_ctx: Arc::new(AtomicU64::new(10_000_000)),
            per_mille: Arc::new(AtomicU64::new(4_000)),
            named: Arc::new(AtomicBool::new(true)),
            other: Arc::new(AtomicBool::new(false)),
            report_usage: Arc::new(AtomicBool::new(false)),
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

    /// The switch: a narrower window and a denser tokenizer than the one the session grew on. The
    /// `/models` card's effect on the door, with nothing else about it.
    fn switch_to(&self, n_ctx: u64, per_mille: u64) {
        self.n_ctx.store(n_ctx, Ordering::SeqCst);
        self.per_mille.store(per_mille, Ordering::SeqCst);
        self.clear_asks();
    }

    /// Forget what was asked. The fold's asks are the ones under test; the history's are not.
    fn clear_asks(&self) {
        self.asked.lock().unwrap().clear();
    }

    fn refusals_are_unnamed(&self) {
        self.named.store(false, Ordering::SeqCst);
    }

    /// Make every successful answer report this door's own prompt count, as llama-server does.
    fn reports_usage(&self) {
        self.report_usage.store(true, Ordering::SeqCst);
    }

    /// Answer everything with a 400 that is NOT about length: the fold has no number to shrink by
    /// and no reason to ask twice.
    fn refuse_everything_else(&self) {
        self.n_ctx.store(1, Ordering::SeqCst);
        self.named.store(false, Ordering::SeqCst);
        self.other.store(true, Ordering::SeqCst);
    }

    fn asked(&self) -> Vec<u64> {
        self.asked.lock().unwrap().clone()
    }
}

/// What the door was asked, and what it answered. A `GET` is the daemon asking about the door, not
/// a round: it is refused quietly and not counted.
fn answer(mut stream: TcpStream, door: &Door) -> std::io::Result<()> {
    let (line, body) = drain(&mut stream);
    if line.starts_with("GET ") {
        return stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
    }
    let counted = prompt_tokens(&body, door.per_mille.load(Ordering::SeqCst));
    door.asked.lock().unwrap().push(counted);
    let limit = door.n_ctx.load(Ordering::SeqCst);
    if counted > limit {
        let body = if door.other.load(Ordering::SeqCst) {
            r#"{"error":{"message":"the request was refused","code":"invalid_request"}}"#
                .to_string()
        } else if door.named.load(Ordering::SeqCst) {
            // llama.cpp's own body, in its own words.
            format!(
                r#"{{"error":{{"code":400,"message":"request ({counted} tokens) exceeds the available context size ({limit} tokens), try increasing it","type":"exceed_context_size_error","n_prompt_tokens":{counted},"n_ctx":{limit}}}}}"#
            )
        } else {
            r#"{"error":{"message":"request exceeds the available context size, try increasing it","type":"exceed_context_size_error"}}"#.to_string()
        };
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
    if door.report_usage.load(Ordering::SeqCst) {
        sse.push_str(&format!(
            "data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":{counted},\"completion_tokens\":4}}}}\n\n"
        ));
    } else {
        sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
    }
    sse.push_str("data: [DONE]\n\n");
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{sse}",
        sse.len()
    )
    .and_then(|()| stream.flush())
}

/// What the door counts a request's prompt as: every word of every message and the tool schemas it
/// carries, at this door's own density. `per_mille` of 4000 is one token per byte, which is what
/// this box's byte vocabulary counts - so a door at 4000 and the ledger agree, and a denser one is
/// a different tokenizer reading the same text.
fn prompt_tokens(body: &str, per_mille: u64) -> u64 {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return (body.len() as u64) * per_mille / 4000;
    };
    let bytes = v
        .get("messages")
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
                // The schemas are in the prompt the model reads, wherever the door ships them: the
                // ledger's message zero is the same text, which is why this fixture's numbers line
                // up with `ledger_len` only when they are counted here.
                + v
                    .get("tools")
                    .map(|t| serde_json::to_string(t).map(|s| s.len() as u64).unwrap_or(0))
                    .unwrap_or(0)
        })
        .unwrap_or(0);
    (bytes * per_mille) / 4000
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

/// `harness::wall::MAX_FOLD_ATTEMPTS`, which the crate keeps to itself. Pinned here so a bound that
/// quietly grows is a test failure and not an unbounded loop against a door that never yields.
const MAX_ASKS: usize = 4;

/// A provider session on the byte vocabulary - no GGUF, no weights, no server but this one. The
/// window and everything else is the test's to set.
fn opened(dir: &TempDir, door: &Door, session: &str, window: u64) -> (Harness, Arc<Hub>) {
    opened_with(dir, door, session, window, |_| {})
}

/// [`opened`] with one more change to the config before the session opens, for a fixture that
/// needs a bigger system prompt than this box composes.
fn opened_with(
    dir: &TempDir,
    door: &Door,
    session: &str,
    window: u64,
    tweak: impl FnOnce(&mut Config),
) -> (Harness, Arc<Hub>) {
    let config = dir.path().join("config");
    std::fs::create_dir_all(config.join("letibot")).expect("the config dir");
    std::fs::write(
        config.join("letibot/providers.toml"),
        format!(
            "# Written by crates/harnessd/tests/fold_fits_the_door.rs\n[deepseek]\nkey = \"sk-test\"\nurl = \"{}\"\n",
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
    // The byte vocabulary: four bytes a token, no model file anywhere. The fold's arithmetic is
    // the same arithmetic; only the counting is this box's.
    cfg.vocab_gguf = None;
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-chat".into()),
        api_key: None,
        thinking: false,
    });
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    // The wall is the fold's door and this file is about what the fold does AFTER it is refused;
    // a pre-emptive fold mid-history would measure something else.
    cfg.auto_compact = false;
    cfg.context_window = Some(window);
    cfg.store = Some(dir.path().join("sessions.db"));
    cfg.session_id = session.into();
    tweak(&mut cfg);

    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    let hub = Hub::new(&cfg.session_id);
    let h = Harness::open(&parts, cfg, hub.clone()).expect("the session must open");
    (h, hub)
}

/// What this box seats as message zero, in the byte ledger's tokens: every fold's arithmetic is
/// measured against it, and a fixture that hard-codes it is written for one box's prompt.
fn box_prefix(door: &Door, dir: &TempDir) -> u64 {
    let (h, _hub) = opened(dir, door, "r560-prefix-probe", 8_000_000);
    h.ledger_len() as u64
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

fn warnings_of(hub: &Hub) -> Vec<(String, String)> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
            _ => None,
        })
        .collect()
}

fn said(warnings: &[(String, String)], code: &str) -> Option<String> {
    warnings
        .iter()
        .find(|(c, _)| c == code)
        .map(|(_, d)| d.clone())
}

static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// THE FIELD CASE. A conversation grown on a wide door, switched to a narrow one whose tokenizer
/// reads the same bytes 60% larger: the fold it plans is sized by the wide model's measurement, the
/// narrow door refuses it for length - and the fold comes back with a smaller plan and lands.
#[test]
fn a_fold_the_door_refuses_for_length_is_planned_again_and_lands() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-fold-fits-the-door");
    let prefix = box_prefix(&door, &dir);
    // A window the fold can plan inside (the record, the ask and the pass need room beside the
    // prompt) and that the door's own count of a full pass outgrows.
    let window = prefix + 300_000;
    let (mut h, hub) = opened(&dir, &door, "r560-fold-shrink", window);

    // Twice the window of conversation; this box's byte vocabulary counts a token as a byte, so
    // the resident is twice the window in the same units the door is measured in.
    let rows = (2 * window as usize) / ROW_BYTES + 1;
    history(&mut h, rows, "grown");
    let resident = h.ledger_len() as u64;
    println!(
        "prefix {prefix}, window {window}, resident {resident} ledger token(s) over {rows} row(s)"
    );
    assert!(
        resident >= 2 * window,
        "the history must be twice the window it is folded into: {resident} vs {window}"
    );

    // The switch: the same conversation, a door half the size whose tokenizer reads it 60% denser
    // than the byte ledger - and the fold is still planned against the number the wide model left.
    door.switch_to(window, 6_400);
    let out = h.compact();
    let asked = door.asked();
    println!(
        "the door was asked {} time(s): {:?} against n_ctx {window}",
        asked.len(),
        asked
    );
    let over: Vec<u64> = asked.iter().copied().filter(|t| *t > window).collect();
    assert!(
        !over.is_empty(),
        "the first plan is sized by the wide model's measurement, so the narrow door must refuse \
         it - the fixture would prove nothing otherwise. Asked: {asked:?}"
    );
    out.expect(
        "the fold lands: the refusal is the door's own window, and the next plan is sized by it",
    );

    // Only the attempt that learned the door's number may go over it. Everything after is inside.
    let first = asked.iter().position(|t| *t > window).expect("the refusal");
    for (i, t) in asked.iter().enumerate().skip(first + 1) {
        assert!(
            *t <= window,
            "request {i} of {} is {t} tokens against a window of {window}: the refusal taught \
             nothing. Every ask: {asked:?}",
            asked.len()
        );
    }
    assert!(
        asked
            .get(first + 1)
            .is_some_and(|next| *next < asked[first]),
        "nothing smaller was asked after the refusal at {}: the plan was not re-sized",
        asked[first]
    );
    // The refusal was a rolling pass's, and the fold said so and planned that pass again under the
    // door's own count - the whole fold was not restarted from its first pass.
    let note = said(&warnings_of(&hub), "fold_pass_refused")
        .or_else(|| said(&warnings_of(&hub), "fold_refused_smaller"))
        .expect("the fold says it was refused and what it planned instead");
    assert!(
        note.contains(&window.to_string()),
        "the note names the door's own window: {note}"
    );
    assert!(
        (h.ledger_len() as u64) < resident,
        "a fold that lands makes the base smaller"
    );
}

/// A door that refuses for length and names NO numbers - a thinner body than llama.cpp's - is still
/// a refusal for length. The fold asks again with less, never the same thing twice, and stops
/// inside its bound with a note rather than asking until the daemon gives up on it.
#[test]
fn a_refusal_that_names_no_numbers_asks_again_with_less_and_stops() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-fold-unnamed-refusal");
    let prefix = box_prefix(&door, &dir);
    let window = prefix + 300_000;
    let (mut h, hub) = opened(&dir, &door, "r560-fold-unnamed", window);
    history(&mut h, (2 * window as usize) / ROW_BYTES + 1, "grown");
    door.switch_to(1, 4_000);
    door.refusals_are_unnamed();

    let before = h.ledger_len();
    let out = h.compact();
    let asked = door.asked();
    println!("unnamed refusals, asked {:?} of text", asked);
    assert!(out.is_err(), "a door that refuses everything is not folded");
    assert!(
        asked.len() >= 2,
        "the refusal was answered by asking again, not by giving up at once: {asked:?}"
    );
    assert!(
        asked.len() <= MAX_ASKS,
        "one compaction asks the door at most {MAX_ASKS} time(s), got {asked:?}"
    );
    for pair in asked.windows(2) {
        assert!(
            pair[1] < pair[0],
            "the fold asked {pair:?}: an ask after a refusal must be smaller, never the same"
        );
    }
    assert!(
        said(&warnings_of(&hub), "fold_refused_no_room").is_some(),
        "the give-up is said, and says what the door's window is"
    );
    assert_eq!(
        h.ledger_len(),
        before,
        "a fold that gave up left the conversation where it found it"
    );
}

/// R571 field case: a 114 KB byte prefix (about 29k tokens) against a door at 131k n_ctx that
/// refuses the first plan. The fold must re-plan inside the door's room and land, not call the
/// byte-counted prefix hopeless against the door's token window.
#[test]
fn a_byte_ledger_prompt_is_planned_in_tokens_after_the_door_refuses_the_fold() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    door.switch_to(10_000_000, 1_000);
    door.reports_usage();
    let dir = TempDir::new("harnessd-fold-byte-ledger-prompt");

    // The prefix is about 114 KB: pad the seated system prompt to that size, measured rather than
    // assumed, since the tool schemas are this build's own.
    let base_prefix = {
        let (probe, _) = opened(&dir, &door, "r571-prefix-probe", 8_000_000);
        probe.ledger_len()
    };
    let target_prefix: usize = 114 * 1024;
    let pad = target_prefix.saturating_sub(base_prefix);
    let window = 262_144;
    let (mut h, hub) = opened_with(&dir, &door, "r571-byte-ledger-prompt", window, |cfg| {
        cfg.system.push_str(&"x".repeat(pad))
    });
    let prefix = h.ledger_len() as u64;
    assert!(
        (100 * 1024..=130 * 1024).contains(&prefix),
        "the fixture's prefix is about 114 KB, got {prefix} bytes"
    );

    // Rounds report the door's own count: about four ledger bytes a real tokenizer spends.
    let rows = 12;
    history(&mut h, rows, "grown");
    let (ledger_at, provider) = h
        .config()
        .ledger_scale
        .expect("the rounds measured this door's count");
    assert!(
        ledger_at > 3 * provider && ledger_at < 5 * provider,
        "the door counts about four ledger bytes a token: {ledger_at} bytes to {provider} tokens"
    );
    let resident = h.ledger_len() as u64;
    println!(
        "prefix {prefix} bytes, window {window}, resident {resident} ledger bytes, scale {ledger_at}/{provider} over {rows} row(s)"
    );

    // The door's real slot is half the config window, as on the field's llama-server.
    let n_ctx = 131_072;
    door.switch_to(n_ctx, 1_000);
    let out = h.compact();
    let asked = door.asked();
    println!(
        "the door was asked {} time(s): {:?} against n_ctx {n_ctx}",
        asked.len(),
        asked
    );
    assert!(
        asked.first().is_some_and(|t| *t > n_ctx),
        "the first plan must be over the door's slot for the fixture to prove anything: {asked:?}"
    );
    let report = out.unwrap_or_else(|e| {
        panic!("the fold must be planned in tokens and land, not refused for bytes: {e}")
    });
    assert!(
        report.fork.transcript_id != report.fork.parent_id && report.fork.was_tokens > 0,
        "a fold landed on a new transcript"
    );
    for (i, t) in asked.iter().enumerate().skip(1) {
        assert!(
            *t <= n_ctx,
            "request {i} of {} is {t} tokens against a window of {n_ctx}: the refusal taught \
             nothing. Every ask: {asked:?}",
            asked.len()
        );
    }
    assert!(
        (h.ledger_len() as u64) < resident,
        "a fold that lands makes the base smaller"
    );
    let warnings = warnings_of(&hub);
    assert!(
        !warnings
            .iter()
            .any(|(_, d)| d.contains("PROMPT is") || d.contains("token window")),
        "the fold is not refused as hopeless at a byte-counted prefix: {warnings:?}"
    );
    let note = said(&warnings, "fold_refused_smaller")
        .expect("the fold says it was refused and what it planned instead");
    assert!(
        note.contains(&n_ctx.to_string()),
        "the note names the door's own window: {note}"
    );
}

/// A 400 that is not about length is not a fact about size: the fold does not shrink for it and
/// does not ask twice. Guard against a fix that treats every refusal as the window's.
#[test]
fn a_refusal_about_anything_else_is_asked_once() {
    let _serial = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let door = Door::start();
    let dir = TempDir::new("harnessd-fold-other-refusal");
    let prefix = box_prefix(&door, &dir);
    let window = prefix + 300_000;
    let (mut h, hub) = opened(&dir, &door, "r560-fold-other", window);
    history(&mut h, (2 * window as usize) / ROW_BYTES + 1, "grown");
    door.clear_asks();
    door.refuse_everything_else();

    let out = h.compact();
    let asked = door.asked();
    println!("a 400 about something else, asked {} time(s)", asked.len());
    assert!(out.is_err(), "a refused fold is a failed fold");
    assert_eq!(
        asked.len(),
        1,
        "a refusal with no numbers about length is not a reason to ask again: {asked:?}"
    );
    let w = warnings_of(&hub);
    assert!(
        said(&w, "fold_refused_smaller").is_none() && said(&w, "fold_refused_no_room").is_none(),
        "nothing about a fold shrinking was said about a refusal that is not about length: {w:?}"
    );
}
