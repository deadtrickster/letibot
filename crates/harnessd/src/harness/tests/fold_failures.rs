//! The two classes of pre-wall fold that failed on lab2x1 (85 of 304 in seven days, 2026-12; the
//! counts are `~/.local/share/letibot/metrics.db`'s `kind = 'compaction'` rows, `name = 'pre-wall'`).
//!
//! Class A, 49 failures: a session switched from `glm-coding` to `deepseek41` carried a ~700k-token
//! ledger onto a door with a smaller window. The fold was planned in ledger units through the ratio
//! the session LEFT, so its passes were mis-sized for the door that had to read them; every refused
//! pass failed the whole fold, and the next attempt re-read every pass before it. Class B, 20
//! failures on `darwin`: the summary turn ran its full length and ended without a record (a tool
//! call proposed instead, an empty answer, a record cut by the cap), and the fold was lost with it.
//! The "<3% shrink" the rows showed was the same unchanged ledger counted twice: `n2` was the raw
//! ledger, which leaves out the late block `n1` carries.
//!
//! Every door here is this file's own listener on a loopback port, named by the fixture's own
//! providers file; the operator's `~/.config/letibot/providers.toml` is never read.

use super::*;
use crate::config::CarriedScale;

/// The record the door answers a summary turn with: the sections are what makes a row the harness
/// reads as a record rather than an answer.
const SUMMARY: &str = "## Objective\n- fold a conversation the new door can read in passes\n\
                       ## Work State\n- the fold landed, pass by pass\n";

/// Bytes one history row carries. The byte ledger counts four of them as a token.
const ROW_BYTES: usize = 96 * 1024;

/// What the door answers a summary turn with, in order; a `Record` once the list is spent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Record,
    ToolCall,
    /// A `length` finish with no text and no call: the cap went into thinking nobody wrote down.
    Empty,
}

/// One request the door took, as it counted it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ask {
    /// The prompt, in the door's tokens.
    counted: u64,
    /// The `max_tokens` the request named.
    cap: u64,
    /// Whether the door refused it for length.
    refused: bool,
    /// Whether it was a summary turn (the record's instruction was in it).
    summary: bool,
    /// Whether the door answered it empty.
    empty: bool,
    /// Which history rows (`ROW-<n>`) the prompt carried.
    rows: Vec<usize>,
}

/// The door: an `n_ctx` it refuses anything past, a tokenizer that reads the same bytes at a
/// density of its own, the body shape it refuses with, and every request it took.
struct Door {
    url: String,
    n_ctx: Arc<std::sync::atomic::AtomicU64>,
    /// How densely this door counts, in per-mille of the byte ledger's four-bytes-a-token: 1000 is
    /// four bytes a token (the ledger's own estimate), 1300 a tokenizer that spends 30% more tokens
    /// on the same text - which is what a switch to another model's tokenizer is.
    per_mille: Arc<std::sync::atomic::AtomicU64>,
    /// Whether every successful answer carries `usage`, so the session measures this door's own
    /// count of the prompt.
    usage: Arc<AtomicBool>,
    /// Whether every summary turn is refused with a window just under what it asked for: a door
    /// that will not read the fold however small the pass.
    stubborn: Arc<AtomicBool>,
    script: Arc<Mutex<std::collections::VecDeque<Reply>>>,
    asks: Arc<Mutex<Vec<Ask>>>,
}

impl Door {
    fn start() -> Arc<Door> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let port = listener.local_addr().unwrap().port();
        let door = Arc::new(Door {
            url: format!("http://127.0.0.1:{port}/v1/chat/completions"),
            n_ctx: Arc::new(std::sync::atomic::AtomicU64::new(50_000_000)),
            per_mille: Arc::new(std::sync::atomic::AtomicU64::new(1_000)),
            usage: Arc::new(AtomicBool::new(true)),
            stubborn: Arc::new(AtomicBool::new(false)),
            script: Arc::new(Mutex::new(std::collections::VecDeque::new())),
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

    /// The `/models` switch: a window and a tokenizer, with the asks before it forgotten - the
    /// fold's asks are the ones under test, the history's are not.
    fn switch_to(&self, n_ctx: u64, per_mille: u64) {
        self.n_ctx.store(n_ctx, Ordering::SeqCst);
        self.per_mille.store(per_mille, Ordering::SeqCst);
        self.asks.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// What the door answers the next summary turns with, in order.
    fn script(&self, replies: &[Reply]) {
        let mut script = self.script.lock().unwrap_or_else(|e| e.into_inner());
        script.clear();
        script.extend(replies.iter().copied());
    }

    /// Refuse every summary turn with a window one token under what it asked for, whatever it asks.
    fn refuse_everything_just_barely(&self) {
        self.stubborn.store(true, Ordering::SeqCst);
    }

    fn asks(&self) -> Vec<Ask> {
        self.asks.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn answer(mut stream: std::net::TcpStream, door: &Door) -> std::io::Result<()> {
    use std::io::{Read, Write};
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
    let per_mille = door.per_mille.load(Ordering::SeqCst);
    let counted = prompt_tokens(body, per_mille);
    let value: serde_json::Value = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let cap = value
        .get("max_tokens")
        .and_then(|m| m.as_u64())
        .unwrap_or(0);
    let summary = body.contains("Write the record in exactly these sections");
    let mut rows: Vec<usize> = Vec::new();
    for (at, _) in body.match_indices("ROW-") {
        let digits: String = body[at + 4..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<usize>()
            && !rows.contains(&n)
        {
            rows.push(n);
        }
    }
    let limit = door.n_ctx.load(Ordering::SeqCst);
    // A stubborn door names a window one token under whatever it was asked for, so the fold always
    // has a smaller plan to make and the door always refuses it.
    let stubborn = summary && door.stubborn.load(Ordering::SeqCst);
    let limit = if stubborn {
        counted.saturating_sub(1).max(1)
    } else {
        limit
    };
    let refused = stubborn || counted + cap > limit;
    // A refusal answers nothing, so it spends none of the script.
    let reply = if refused {
        Reply::Record
    } else {
        door.script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or(Reply::Record)
    };
    door.asks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Ask {
            counted,
            cap,
            refused,
            summary,
            empty: summary && reply == Reply::Empty,
            rows,
        });
    if refused {
        // An OpenAI-shaped refusal, deepseek's own words: the total it was asked for, and the
        // messages' share of it apart from the completion's.
        let said = format!(
            "This model's maximum context length is {limit} tokens. However, you requested {} \
             tokens ({counted} in the messages, {cap} in the completion). Please reduce the \
             length of the messages or completion.",
            counted + cap
        );
        let body = serde_json::json!({"error": {"message": said, "type": "invalid_request_error", "code": "context_length_exceeded"}}).to_string();
        return write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
        .and_then(|()| stream.flush());
    }
    let mut sse = String::new();
    if summary && reply == Reply::ToolCall {
        let call = serde_json::json!({"choices":[{"delta":{"tool_calls":[{
            "index": 0,
            "id": "call_summary_1",
            "function": { "name": "read", "arguments": "{\"path\":\"TODO.md\"}" },
        }]}}]});
        sse.push_str(&format!("data: {call}\n\n"));
        sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n");
    } else if summary && reply == Reply::Empty {
        sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n");
    } else {
        for line in SUMMARY.lines() {
            let delta = serde_json::json!({"choices":[{"delta":{"content":format!("{line}\n")}}]});
            sse.push_str(&format!("data: {delta}\n\n"));
        }
        sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
    }
    if door.usage.load(Ordering::SeqCst) {
        sse.push_str(&format!(
            "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":{counted},\"completion_tokens\":12}}}}\n\n"
        ));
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

/// What the door counts a request's prompt as: every byte of every message and of the tool schemas
/// it carries, at this door's own density.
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
                + v.get("tools")
                    .map(|t| {
                        serde_json::to_string(t)
                            .map(|s| s.len() as u64)
                            .unwrap_or(0)
                    })
                    .unwrap_or(0)
        })
        .unwrap_or(0);
    (bytes * per_mille) / 4000
}

/// The fixture's own providers file: two metered doors on the one listener, neither self-hosted.
fn providers(door: &Door) -> String {
    format!(
        "# Written by crates/harnessd/src/harness/tests/fold_failures.rs\n\
         [provider.wide]\nprotocol = \"chat-completions\"\nurl = \"{}\"\nkey = \"k\"\nmodel = \"wide-model\"\n\n\
         [provider.narrow]\nprotocol = \"chat-completions\"\nurl = \"{}\"\nkey = \"k\"\nmodel = \"narrow-model\"\n",
        door.url, door.url
    )
}

/// A provider session on the byte vocabulary - no GGUF, no weights, no server but the fixture's,
/// which its providers file names.
fn opened(bx: &OwnBox, session: &str, window: u64) -> Harness {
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
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "wide".into(),
        model: Some("wide-model".into()),
        api_key: None,
        thinking: false,
    });
    cfg.auto_compact = false;
    cfg.context_window = Some(window);
    cfg.store = Some(bx.workspace().join("sessions.db"));
    let parts = Parts::load(&cfg).expect("a provider session opens on the byte vocabulary");
    Harness::open(&parts, cfg, Hub::new(session)).expect("the session opens")
}

/// A conversation of `rows` rows on the wide door, each a system update carrying its own marker,
/// each answered with the door's count of the prompt so the session measures the wide pair.
fn history(h: &mut Harness, rows: usize) {
    for i in 0..rows {
        let mut text = format!("ROW-{i}: ");
        text.push_str(&"h".repeat(ROW_BYTES - text.len()));
        h.system_update(&text)
            .expect("the history turn must answer");
    }
}

fn warnings_of(h: &Harness) -> Vec<(String, String)> {
    h.hub
        .retained()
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

/// A session grown on the wide door (four bytes a token, every answer reporting its count), then
/// switched to the narrow one as `set_provider` leaves it: the pair carried across and named after
/// the model that measured it, nothing measured on the new door, and the window the new door names.
fn switched(
    bx: &OwnBox,
    door: &Door,
    session: &str,
    rows: usize,
    narrow: u64,
    per_mille: u64,
) -> Harness {
    door.switch_to(50_000_000, 1_000);
    let mut h = opened(bx, session, 2_000_000);
    history(&mut h, rows);
    let (ledger, provider) = h
        .cfg
        .ledger_scale
        .take()
        .expect("the wide door's answers measured its count of this ledger");
    assert!(
        (3..=5).contains(&(ledger / provider)),
        "the wide door counts about four ledger bytes a token: {ledger} bytes to {provider} tokens"
    );
    h.cfg.carried_scale = Some(CarriedScale {
        model: "wide/wide-model".into(),
        ledger,
        provider,
    });
    h.cfg.context_window = Some(narrow);
    door.switch_to(narrow, per_mille);
    h
}

/// CLASS A. A ledger of ~2 MB - 500k tokens as the wide door counted it - on a door whose window is
/// 262144 and whose tokenizer reads the same bytes 30% denser. The first pass is planned by the
/// wide model's measurement and refused; the fold then plans every pass by the door's own count of
/// the pass before, keeps what it has read, and lands. Nothing that answered is sent twice, and no
/// request after a refusal is one the door's numbers had already refused.
#[test]
fn an_oversized_ledger_after_a_switch_is_folded_in_passes_the_door_holds() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-oversized", &providers(&door));
    let narrow = 262_144u64;
    let mut h = switched(&bx, &door, "s-fold-failures-oversized", 20, narrow, 1_300);
    let before = h.ledger_len();
    assert!(
        before as u64 * 13 > 2 * narrow * 4 * 10,
        "the narrow door counts the history at more than two of its windows: {before} bytes"
    );

    let report = h
        .compact()
        .unwrap_or_else(|e| panic!("the fold lands: {e}"));
    let asks = door.asks();
    let summary: Vec<&Ask> = asks.iter().filter(|a| a.summary).collect();
    let refused = summary.iter().filter(|a| a.refused).count();
    println!(
        "the door took {} summary request(s), {refused} refused: {:?}",
        summary.len(),
        summary
            .iter()
            .map(|a| (a.counted, a.cap, a.refused, a.rows.len()))
            .collect::<Vec<_>>()
    );
    assert!(
        (1..=2).contains(&refused),
        "the plan the fold opens with is the wide model's, so the first pass is refused - and \
         only the first: every later plan is the door's own count. {refused} refused of {}",
        summary.len()
    );
    for (i, a) in summary.iter().enumerate().filter(|(_, a)| !a.refused) {
        assert!(
            a.counted + a.cap <= narrow,
            "answered request {i} was {counted} tokens and a cap of {cap} against {narrow}",
            counted = a.counted,
            cap = a.cap
        );
    }
    // Every row was read exactly once by a pass the door answered: a refused pass is planned again
    // from where it stood, and the passes before it are never sent a second time.
    let mut read = std::collections::BTreeMap::<usize, usize>::new();
    for a in summary.iter().filter(|a| !a.refused) {
        for row in &a.rows {
            *read.entry(*row).or_default() += 1;
        }
    }
    for row in 0..20 {
        assert_eq!(
            read.get(&row),
            Some(&1),
            "row {row} was read {read:?}: once by exactly one pass, or the fold re-read a pass"
        );
    }
    let said = said(&warnings_of(&h), "fold_pass_refused")
        .expect("the refusal is said, with what the fold did about it");
    assert!(
        said.contains(&narrow.to_string()) && said.contains("kept"),
        "the row names the door's window and that the passes before are kept: {said}"
    );
    assert!(
        (h.ledger_len() as u64) < before as u64 / 4,
        "a fold that lands makes the base smaller: {} of {before}",
        h.ledger_len()
    );
    assert!(
        report.fork.tail_items == 0,
        "a rolling fold carries no tail"
    );
}

/// CLASS A, the fast failure. A door whose window, over the prefix and the record's own reserve,
/// leaves nothing for a slice: the fold is refused before a single request, with the numbers, and
/// the conversation is where it was. Before this branch the same fold sent its first pass to be
/// refused, re-planned under a window still too large, and gave up after four attempts.
#[test]
fn a_door_with_no_room_for_a_slice_refuses_the_fold_before_asking_it() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-no-room", &providers(&door));
    // The prefix is this box's own, measured through the door rather than assumed.
    door.switch_to(50_000_000, 1_000);
    let probe = opened(&bx, "s-fold-failures-prefix-probe", 2_000_000);
    let prefix = probe.ledger_len() as u64;
    // The window in door tokens: the prefix (four bytes a token) and the record's reserve, and
    // nothing for a slice of the history.
    let window = prefix / 4 + 11_000;
    let mut h = switched(&bx, &door, "s-fold-failures-no-room", 6, window, 1_000);
    let before = h.ledger_len();
    let e = h
        .compact()
        .err()
        .unwrap_or_else(|| panic!("a door with no room for a slice folds nothing"));
    let words = e.to_string();
    assert!(
        words.contains("leaves nothing for a slice") && words.contains(&window.to_string()),
        "the refusal names the door's window and what left no room: {words}"
    );
    assert!(
        door.asks().is_empty(),
        "nothing was sent: {:?}",
        door.asks()
    );
    assert_eq!(h.ledger_len(), before, "the conversation is as it was");
    assert_eq!(
        wall::compaction_failed_because(&e),
        "no_room",
        "and the compaction event says so"
    );
    assert!(
        said(&warnings_of(&h), "fold_refused_no_room").is_some(),
        "the give-up is one row"
    );
}

/// CLASS A, a door that will not read the fold. Every pass refused with numbers that keep naming a
/// window just under what was asked: the fold re-plans under the door's count up to its bound and
/// then stops with the door's numbers, in a handful of requests, instead of four restarts of every
/// pass. (Before: the same ask went out up to `MAX_FOLD_ATTEMPTS` times per plan, each restart
/// re-reading the passes before the refused one.)
#[test]
fn a_door_that_keeps_refusing_ends_the_fold_at_its_bound_with_the_numbers() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-stubborn", &providers(&door));
    let narrow = 262_144u64;
    let mut h = switched(&bx, &door, "s-fold-failures-stubborn", 20, narrow, 1_300);
    let before = h.ledger_len();
    // A door that refuses every summary with a window one token under what it was asked: no pass
    // ever lands, however small the fold makes it.
    door.refuse_everything_just_barely();
    let e = h
        .compact()
        .err()
        .unwrap_or_else(|| panic!("a door that refuses everything folds nothing"));
    let asks = door.asks();
    let summary: Vec<&Ask> = asks.iter().filter(|a| a.summary).collect();
    assert_eq!(
        summary.len() as u32,
        letibot_turn::MAX_PASS_REPLANS + 1,
        "the first plan, then one re-plan per refusal up to the bound, and no more",
    );
    assert!(
        summary.iter().all(|a| a.refused),
        "and every one of them was refused: {summary:?}"
    );
    let words = e.to_string();
    assert!(
        words.contains("refused pass 1") && words.contains("Nothing was compacted"),
        "the failure names the pass and says nothing changed: {words}"
    );
    assert_eq!(h.ledger_len(), before);
    assert_eq!(
        wall::compaction_failed_because(&e),
        "door_refused_length",
        "and the compaction event says so"
    );
}

/// CLASS B. An agentic door with its tools in the cached prefix answers the summary turn with a
/// tool call: asked once more, with the attempt taken back and the record named, it writes the
/// record and the fold lands. Before this the first such answer refused the fold, and the whole
/// generation was spent for nothing - one of the shapes a `darwin` fold failed in at ~280 s.
#[test]
fn a_summary_that_proposes_a_tool_call_is_asked_once_more_and_the_fold_lands() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-tool-call", &providers(&door));
    door.switch_to(2_000_000, 1_000);
    let mut h = opened(&bx, "s-fold-failures-tool-call", 1_000_000);
    history(&mut h, 6);
    let before = h.ledger_len();
    door.script(&[Reply::ToolCall, Reply::Record]);
    door.switch_to(2_000_000, 1_000);

    h.compact()
        .unwrap_or_else(|e| panic!("the re-ask writes the record and the fold lands: {e}"));
    let summary = door.asks().into_iter().filter(|a| a.summary).count();
    assert_eq!(summary, 2, "the tool call, then the record");
    let warnings = warnings_of(&h);
    assert!(
        said(&warnings, "summary_refused").is_none(),
        "a re-ask that landed refuses nothing: {warnings:?}"
    );
    assert!(
        (h.ledger_len() as u64) * 2 < before as u64,
        "the fold landed on the record, and the base is less than half the history: {} of {before}",
        h.ledger_len()
    );

    // A door that answers the re-ask with a tool call too is refused, with the reason, and nothing
    // of either attempt stays in the conversation.
    let items = h.items().to_vec();
    let ledger = h.ledger_len();
    door.script(&[Reply::ToolCall, Reply::ToolCall, Reply::ToolCall]);
    let e = h
        .compact()
        .err()
        .unwrap_or_else(|| panic!("a summary that keeps proposing tool calls is refused"));
    let words = e.to_string();
    assert!(
        words.contains("tool call"),
        "the refusal names what the summary proposed: {words}"
    );
    assert_eq!(
        wall::compaction_failed_because(&e),
        "summary_refused",
        "and the compaction event says so"
    );
    assert_eq!(
        h.items(),
        items,
        "two refused attempts leave the prompt as it was"
    );
    assert_eq!(h.ledger_len(), ledger);
}

/// A pass that answers with nothing is asked again on the session's salvage cap, three, as the
/// session's own turns are - and the two-half fold's first half lands on its third ask. One salvage
/// per pass failed the fold on the second empty answer, the whole first half read for nothing.
#[test]
fn a_pass_that_answers_empty_twice_is_asked_a_third_time_and_the_fold_lands() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-salvage", &providers(&door));
    door.switch_to(50_000_000, 1_000);
    // Six rows are two halves of three on this window, and no fold in place.
    let mut h = opened(&bx, "s-fold-failures-salvage", 160_000);
    history(&mut h, 6);
    let transcript = h.transcript_id().to_string();
    door.script(&[Reply::Empty, Reply::Empty, Reply::Record]);

    h.compact()
        .unwrap_or_else(|e| panic!("the third ask writes the first half's record: {e}"));
    let summary: Vec<Ask> = door.asks().into_iter().filter(|a| a.summary).collect();
    let rows: Vec<&[usize]> = summary.iter().map(|a| a.rows.as_slice()).collect();
    assert_eq!(
        summary.iter().map(|a| a.empty).collect::<Vec<bool>>(),
        vec![true, true, false],
        "the first half: empty, empty, record; the second half is carried verbatim: {rows:?}"
    );
    assert!(
        summary.iter().all(|a| a.rows == vec![0, 1, 2]),
        "every ask read the same three rows, from where it stood"
    );
    let base: Vec<String> = h
        .items()
        .iter()
        .map(|i| serde_json::to_string(i).expect("a row"))
        .collect();
    assert!(
        base.iter().any(|r| r.contains("ROW-3")) && base.iter().any(|r| r.contains("ROW-5")),
        "the second half is the new base's tail, verbatim"
    );
    assert!(
        !base.iter().any(|r| r.contains("ROW-0:")) && !base.iter().any(|r| r.contains("ROW-2:")),
        "and the first half stands as its record"
    );
    assert_ne!(
        h.transcript_id(),
        transcript,
        "the fold is a fork onto a transcript of its own: the record, then rows 3 to 5"
    );
    assert!(
        said(&warnings_of(&h), "summary_refused").is_none(),
        "nothing was refused"
    );
}

/// The cold-wake fold is metered on the SENT prompt on both sides, late block included, as the
/// pre-wall door's is. Its `before` was the raw ledger, which leaves the late block out, so next to
/// an `after` read off the sent prompt a fold that failed read as a small one that landed.
#[test]
fn a_cold_wake_fold_is_metered_on_the_sent_prompt_on_both_sides() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-cold-wake", &providers(&door));
    door.switch_to(50_000_000, 1_000);
    let mut h = opened(&bx, "s-fold-failures-cold-wake", 2_000_000);
    history(&mut h, 6);
    // The door the cold wake runs through: automatic compaction on, and a late block the ledger's
    // rows do not carry.
    h.set_late_system("Standing notes the wake would read cold.".into());
    let late = h.session.late_tokens().len() as u64;
    assert!(late > 0, "the fixture carries a late block");
    h.cfg.auto_compact = true;
    let before = h.sent_len();
    assert!(
        before > h.session.ledger.len() as u64,
        "the sent prompt carries the late block: {before} against {} ledger rows",
        h.session.ledger.len()
    );

    let (ran, got) = letibot_metrics::capture(|| {
        h.cold_wake_fold(
            1,
            std::time::Duration::from_secs(300),
            std::time::Duration::from_secs(55 * 60),
        )
    });
    assert!(ran, "over the bound, the fold runs");
    let event = got
        .iter()
        .find(|e| e.kind == letibot_metrics::kind::COMPACTION)
        .expect("the fold is metered");
    assert_eq!(event.name.as_deref(), Some("cold-wake"));
    assert_eq!(
        event.get("before_ledger"),
        Some(&before.into()),
        "the before is the sent prompt, late block included: {:?}",
        event
    );
    assert_eq!(
        event.get("after_ledger"),
        Some(&(h.sent_len()).into()),
        "and the after is read the same way, after the fold"
    );
}

/// The shortest record worth writing is the model's tokens, and the ledger pays the measured pair
/// for them: on a byte ledger against a door counting four bytes a token, 2,000 tokens are about
/// 8,000 ledger units. Held back in the model's tokens alone, the base a fold aimed at sat up to
/// 6,000 under the wall it was judged against.
#[test]
fn the_shortest_record_is_held_back_at_its_ledger_cost() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-shortest", &providers(&door));
    let h = switched(&bx, &door, "s-fold-failures-shortest", 6, 262_144, 1_000);
    let (ledger, provider) = h
        .cfg
        .scale()
        .expect("the wide door measured its count of this ledger");
    assert_eq!(
        h.shortest_record(),
        letibot_turn::MIN_SUMMARY_TOKENS * ledger / provider,
        "the record's tokens through the pair the session measured"
    );
    assert!(
        h.shortest_record() > letibot_turn::MIN_SUMMARY_TOKENS * 3,
        "four ledger bytes to the door's token: {}",
        h.shortest_record()
    );
    // A door counting the ledger one for one pays the record its own tokens, and no more.
    door.switch_to(50_000_000, 4_000);
    let mut one = opened(&bx, "s-fold-failures-shortest-1", 2_000_000);
    history(&mut one, 2);
    let shortest = one.shortest_record();
    assert!(
        (letibot_turn::MIN_SUMMARY_TOKENS..letibot_turn::MIN_SUMMARY_TOKENS * 3 / 2)
            .contains(&shortest),
        "a one-for-one door: {shortest}"
    );
}

/// The in-place gate holds back the request the in-place turn is SENT - the cap of the record's own
/// budget plus the ask - and not the largest record any window buys. On a door counting one token a
/// byte, a conversation the window's arithmetic admits in place (`resident + 8192 + thinking`) sits
/// with 19,000 to spare: under the 22,000 the gate held back, over the cap the turn is sent. It
/// stays in place, one request carrying the whole conversation.
#[test]
fn a_fold_the_window_admits_in_place_stays_in_place_when_the_door_holds_the_request() {
    let door = Door::start();
    let bx = OwnBox::reading("fold-failures-in-place", &providers(&door));
    // One token a byte: the ledger's count and the door's are one, so the reserves are arithmetic.
    door.switch_to(50_000_000, 4_000);
    let mut h = opened(&bx, "s-fold-failures-in-place", 50_000_000);
    let mut text = String::from("ROW-0: ");
    text.push_str(&"h".repeat(20_000 - text.len()));
    h.system_update(&text)
        .expect("the history turn must answer");
    // The window in the door's own count of the conversation as it stands, with the old path's
    // room to spare: the request the turn is sent is the conversation, its instruction and the cap.
    let counted = door
        .asks()
        .last()
        .expect("the door counted the history turn")
        .counted;
    let window = counted + 19_000;
    h.cfg.context_window = Some(window);
    let transcript = h.transcript_id().to_string();

    let report = h
        .compact()
        .unwrap_or_else(|e| panic!("the fold lands in place: {e}"));
    let budget = report
        .summary_turn
        .budget
        .expect("an in-place record is sized by a budget");
    let asks = door.asks();
    let summary: Vec<&Ask> = asks.iter().filter(|a| a.summary).collect();
    assert_eq!(summary.len(), 1, "one request, in place: {:?}", asks);
    let ask = summary[0];
    assert_eq!(ask.rows, vec![0], "carrying the whole conversation");
    assert!(
        !ask.refused && ask.counted + ask.cap <= window,
        "and the door held it: {ask:?} against {window}"
    );
    assert_eq!(
        ask.cap,
        u64::from(letibot_turn::summary_output_tokens(Some(&budget))),
        "the cap is the one the gate held back"
    );
    let spare = window - counted;
    assert!(
        letibot_turn::MAX_SUMMARY_TOKENS
            + letibot_turn::SUMMARY_REASONING_TOKENS
            + letibot_turn::compaction::ASK_ROOM
            > spare
            && ask.cap + letibot_turn::compaction::ASK_ROOM < spare,
        "the fixture sits in the band the largest-record reserve cut and the sent cap does not: \
         {spare} to spare, cap {}",
        ask.cap
    );
    assert_ne!(
        h.transcript_id(),
        transcript,
        "the fold is a fork onto a transcript of its own, record and all"
    );
}

/// Why a fold failed, as the compaction event's `why`: every ending the fold has, one word each,
/// so the next week of rows is counted by cause instead of read out of the code.
#[test]
fn every_fold_failure_has_its_word() {
    use letibot_turn::TurnFailure;
    let cut = HarnessError::Turn(TurnFailure::SummaryCutOff {
        turn_id: "t".into(),
        cap: 20_000,
        raised: 35_000,
        generated: 35_000,
        reasoning: 20_000,
        wrote: 0,
        asked: 48_000,
    });
    assert_eq!(wall::compaction_failed_because(&cut), "summary_cut_off");
    assert_eq!(
        wall::compaction_failed_because(&HarnessError::Turn(TurnFailure::Cancelled)),
        "cancelled"
    );
    let refusal = HarnessError::Turn(TurnFailure::Http(letibot_turn::HttpError::Status {
        code: 400,
        body: "This model's maximum context length is 262144 tokens. However, you requested \
               307000 tokens (287000 in the messages, 20000 in the completion)."
            .into(),
        retry_after: None,
    }));
    assert_eq!(
        wall::compaction_failed_because(&refusal),
        "door_refused_length"
    );
    assert_eq!(
        wall::compaction_failed_because(&HarnessError::Endpoint {
            said: "the ladder stopped".into(),
            cause: letibot_turn::HttpError::Status {
                code: 503,
                body: "busy".into(),
                retry_after: None,
            },
        }),
        "endpoint"
    );
    for (said, why) in [
        (
            "the summary turn proposed 1 tool call(s); a summary is a record",
            "summary_refused",
        ),
        (
            "the summary turn answered with no text (24 token(s) generated",
            "empty_summary",
        ),
        (
            "the door refused pass 3 of the fold for length (it counted 1, its window is 2)",
            "door_refused_length",
        ),
        (
            "the door's window is 262144 and the prompt's prefix (1000) ... leaves nothing for a slice",
            "no_room",
        ),
        ("no context window is known for deepseek41", "no_window"),
        ("something else entirely", "setup"),
    ] {
        assert_eq!(
            wall::compaction_failed_because(&HarnessError::Setup(said.into())),
            why,
            "{said}"
        );
    }
}
