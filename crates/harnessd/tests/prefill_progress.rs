//! Where a self-hosted door's prefill progress comes from, through a real harness and a loopback
//! door: the stream's own `prompt_progress` chunks when the door answers `return_progress` (and
//! then nothing is polled at all), `GET /slots` when a chat-completions stream says nothing, and
//! `GET /metrics.json` for a door that is sushi's shape. A door that answers NONE of them - a
//! TensorFold route that ignores `return_progress` and serves no endpoint - still gets a bar, the one
//! the daemon guesses from the prompt's size and the speed this door has shown, and it is marked as a
//! guess. The stub records every path it was asked for, which is how "no 404 storm" and "the probe is
//! made once" are measured rather than assumed.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_harnessd::Parts;
use letibot_harnessd::config::{Config, ProviderConfig, Seat};
use letibot_harnessd::harness::Harness;
use letibot_harnessd::turn_tail::{Bare, Door, run_turn};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};

/// The prompt. Nothing tool-shaped in it: where a round is sent is this file's subject.
const PROMPT: &str = "say hello";

/// The answer a door streams once its prefill is done. A marker, so the row can be found.
const ANSWER: &str = "hello";

/// The prompt's length, as the door reports it: big enough that a bar is worth drawing.
const TOTAL: u64 = 4000;

/// How one door publishes its prefill.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// `return_progress` on the chat-completions stream, as llama.cpp answers it.
    Stream,
    /// A silent stream and llama.cpp's own `/slots`.
    Slots,
    /// A silent stream and sushi's `/metrics.json`.
    Metrics,
    /// The same gauges with every slot taken: nothing is prefilling and the door holds the request.
    Waiting,
    /// The operator's door: the stream ignores `return_progress` AND the door answers no progress
    /// endpoint at all, so nothing is measured and the bar can only be guessed.
    Silent,
}

/// A door on loopback that records every request it was asked for, and answers the three endpoints
/// this file is about as `kind` says.
#[derive(Clone)]
struct Stub {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
    /// A request body is what a round is; a bare `GET` is the watch asking an endpoint.
    bodies: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    fn serve(kind: Kind) -> Stub {
        let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
        let port = listener.local_addr().unwrap().port();
        let seen: Arc<Mutex<Vec<String>>> = Default::default();
        let bodies: Arc<Mutex<Vec<String>>> = Default::default();
        let (record, bodies_in_door) = (seen.clone(), bodies.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let (request, body) = read_request(&mut s);
                let path = request
                    .lines()
                    .next()
                    .and_then(|l| l.split(' ').nth(1))
                    .unwrap_or("")
                    .to_string();
                record
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(path.clone());
                if !body.is_empty() {
                    bodies_in_door
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(body);
                }
                // One thread per connection: the silent-stream doors hold theirs open while the
                // watch polls, and an accept loop held there would make the poll wait for a round.
                std::thread::spawn(move || match path.as_str() {
                    "/metrics.json" if kind == Kind::Metrics => {
                        // A prefill that moves, so the watch has something to publish.
                        let live = TOTAL / 2;
                        let body = format!(
                            "{{\"gauges\":{{\"requests_prefilling\":1,\
                             \"prefill_tokens_live\":{live},\
                             \"prefill_tokens_expected\":{TOTAL}}}}}"
                        );
                        reply(&mut s, 200, "application/json", &body);
                    }
                    "/metrics.json" if kind == Kind::Waiting => {
                        // The line in front of us, and no token counter to read: the door holds the
                        // request for a slot, which is the fact the bar cannot carry.
                        let body = "{\"gauges\":{\"requests_prefilling\":0,\
                             \"prefill_tokens_live\":0,\"prefill_tokens_expected\":0,\
                             \"requests_waiting\":3,\"requests_running\":2}}"
                            .to_string();
                        reply(&mut s, 200, "application/json", &body);
                    }
                    "/slots" if kind == Kind::Slots => {
                        // `llama-server`'s own shape, one object per slot, mid-prefill.
                        let body = format!(
                            "[{{\"id\":0,\"n_ctx\":32768,\"is_processing\":true,\"id_task\":7,\
                             \"n_prompt_tokens\":{TOTAL},\
                             \"n_prompt_tokens_processed\":{},\
                             \"n_prompt_tokens_cache\":0}}]",
                            TOTAL / 2
                        );
                        reply(&mut s, 200, "application/json", &body);
                    }
                    "/metrics.json" | "/slots" => reply(&mut s, 404, "application/json", ""),
                    _ => {
                        let progress = matches!(kind, Kind::Stream);
                        if progress {
                            stream_answer(&mut s, true);
                        } else {
                            // Long enough that the round waits for its first token while the watch
                            // polls - the wait is the thing a bar is drawn for. A door holding every
                            // slot is the same wait with nothing even started.
                            std::thread::sleep(Duration::from_millis(if kind == Kind::Waiting {
                                3000
                            } else {
                                2500
                            }));
                            stream_answer(&mut s, false);
                        }
                    }
                });
            }
        });
        Stub { port, seen, bodies }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }

    /// Every path asked for, in order.
    fn paths(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// How often `path` was asked for.
    fn asked(&self, path: &str) -> usize {
        self.paths().iter().filter(|p| *p == path).count()
    }

    /// The bodies of the rounds this door was sent.
    fn bodies(&self) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Drain one request off the socket: the head, then the body `content-length` names.
fn read_request(s: &mut TcpStream) -> (String, String) {
    let mut acc: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if let Some(head_end) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
            let have = acc.len() - (head_end + 4);
            let want = acc[..head_end]
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = String::from_utf8_lossy(line);
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if have >= want {
                let head = String::from_utf8_lossy(&acc[..head_end]).into_owned();
                let body =
                    String::from_utf8_lossy(&acc[head_end + 4..head_end + 4 + want]).into_owned();
                return (head, body);
            }
        }
        if acc.len() > (1 << 22) {
            break;
        }
    }
    (String::from_utf8_lossy(&acc).into_owned(), String::new())
}

fn reply(s: &mut TcpStream, status: u16, mime: &str, body: &str) {
    let why = match status {
        200 => "OK",
        _ => "Not Found",
    };
    let _ = write!(
        s,
        "HTTP/1.1 {status} {why}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

/// One round as SSE. With `progress`, the prompt's own counters ride on the first two chunks, as
/// `return_progress: true` makes llama.cpp send them; without it, the stream is text only.
fn stream_answer(s: &mut TcpStream, progress: bool) {
    let mut body = String::new();
    if progress {
        for processed in [0, TOTAL / 2] {
            body.push_str(&format!(
                "data: {}\n\n",
                serde_json::json!({
                    "choices": [{"index": 0, "finish_reason": null,
                                 "delta": {"role": "assistant", "content": null}}],
                    "prompt_progress": {
                        "total": TOTAL, "cache": 0, "processed": processed, "time_ms": 1,
                    },
                })
            ));
        }
    }
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices": [{"delta": {"content": ANSWER}}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})
    ));
    body.push_str(&format!(
        "data: {}\n\n",
        serde_json::json!({"choices": [], "usage": {
            "prompt_tokens": TOTAL, "completion_tokens": 1,
        }})
    ));
    body.push_str("data: [DONE]\n\n");
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

/// Every prefill reading the session published FROM THE DOOR, as `(processed, total)` in order - the
/// frames the door measured about itself, which is what the three measured kinds are judged on. The
/// daemon's own guesses are `guesses`.
fn readings(hub: &Hub, from: usize) -> Vec<(u64, u64)> {
    hub.retained()
        .into_iter()
        .skip(from)
        .filter_map(|e| match e.event {
            SessionEvent::PromptProgress { progress, .. } if !progress.estimated => {
                Some((progress.processed, progress.total))
            }
            _ => None,
        })
        .collect()
}

/// Every prefill frame the DAEMON guessed, in order: the bar a door that says nothing about its own
/// prefill gets anyway, and the only frames a head may not call a measurement.
fn guesses(hub: &Hub, from: usize) -> Vec<letibot_sessionlog::PromptProgress> {
    hub.retained()
        .into_iter()
        .skip(from)
        .filter_map(|e| match e.event {
            SessionEvent::PromptProgress { progress, .. } if progress.estimated => Some(progress),
            _ => None,
        })
        .collect()
}

/// What the door said about the line in front of this round: `(host, depth)`, in order.
fn depths(hub: &Hub, from: usize) -> Vec<(String, u64)> {
    hub.retained()
        .into_iter()
        .skip(from)
        .filter_map(|e| match e.event {
            SessionEvent::DoorQueue { host, queued, .. } => Some((host, queued)),
            _ => None,
        })
        .collect()
}

/// A config for one session of this file, on the byte vocabulary and one self-hosted door, so
/// nothing here needs a GGUF, a llama.cpp or a model file of any kind.
fn config(scratch: &std::path::Path, tag: &str, door: &str) -> Config {
    let ws = scratch.join(format!("ws-{tag}"));
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.dialect = letibot_harnessd::Dialect::Qwen;
    cfg.seat = Seat::Leticode;
    cfg.unconfined = true;
    cfg.allow_bash = false;
    cfg.vocab_gguf = None;
    cfg.web_search = None;
    cfg.permission = Vec::new();
    // No wall, so a compaction door in the middle of a prefill is not a second subject.
    cfg.context_window = Some(1_000_000);
    cfg.http_retries = 0;
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.session_id = format!("prefill-{tag}");
    cfg.provider = Some(ProviderConfig {
        name: door.to_string(),
        model: Some("qwen-3.8-flash-next".to_string()),
        api_key: None,
        thinking: false,
    });
    cfg
}

/// One session on `door`, opened on its own registry and hub, with `turns` prompts run on this
/// thread. The hub comes back as well as the readings, which is where everything this file asserts
/// on lives - the bar and the door's queue depth alike.
fn run(parts: &Parts, cfg: &Config, door_url: &str, turns: usize) -> (Arc<Hub>, Vec<(u64, u64)>) {
    let registry = Registry::new();
    let hub = registry.new_hub(cfg.session_id.clone());
    registry
        .adopt(
            hub.clone(),
            cfg.session_id.clone(),
            SessionWiring {
                model: cfg.model.clone(),
                dialect: "qwen".into(),
                endpoint: door_url.to_string(),
                workspace: cfg.workspace.display().to_string(),
            },
            None,
        )
        .expect("the session is in the registry");
    let mut h = Harness::open_with_registry(
        parts,
        cfg.clone(),
        hub.clone(),
        None,
        None,
        registry.clone(),
    )
    .expect("the session opens");
    let before = hub.retained().len();
    for _ in 0..turns {
        run_turn(&mut h, &mut Bare, Door::Prompt, |h| {
            h.submit_operator(PROMPT).map(Some)
        })
        .expect("a spoken turn always runs")
        .expect("the turn runs");
    }
    let seen = readings(&hub, before);
    drop(h);
    registry.close();
    (hub, seen)
}

#[test]
fn a_self_hosted_doors_prefill_comes_off_the_stream_or_its_own_endpoints() {
    // The operator's `providers.toml` and their keys must not be touched: point the config home at a
    // scratch directory for this process before any thread that reads config exists.
    let scratch = letibot_sessionlog::testing::scratch("letibot-prefill-progress");
    std::fs::create_dir_all(scratch.join("letibot")).expect("the scratch config dir");
    // SAFETY: this binary has ONE test, and these are set before the threads below start.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &scratch);
        std::env::set_var("XDG_DATA_HOME", &scratch);
        std::env::remove_var("DARWIN_API_KEY");
        std::env::remove_var("SILENT_API_KEY");
        std::env::remove_var("SUSHI_API_KEY");
    }
    let on_the_stream = Stub::serve(Kind::Stream);
    let silent = Stub::serve(Kind::Slots);
    let metrics = Stub::serve(Kind::Metrics);
    let held = Stub::serve(Kind::Waiting);
    let guessing = Stub::serve(Kind::Silent);
    let file = |door: &str, url: &str| {
        format!(
            "[provider.{door}]\nprotocol = \"chat-completions\"\nkey = \"sk-not-used\"\n\
             model = \"qwen-3.8-flash-next\"\nhosting = \"self\"\nurl = \"{url}\"\n"
        )
    };
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "# Written by prefill_progress.rs. Nothing here is the operator's file.\n\
             {}{}{}{}{}",
            file("darwin", &on_the_stream.url()),
            file("silent", &silent.url()),
            file("sushi", &metrics.url()),
            file("held", &held.url()),
            file("guess", &guessing.url()),
        ),
    )
    .expect("the config file");

    let base = config(&scratch, "parts", "darwin");
    let parts = Parts::load(&base).expect("the byte vocabulary needs no model file");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();

    // ── A. The door answers `return_progress`: the stream carries the bar ─────────────────────
    let cfg = config(&scratch, "stream", "darwin");
    let (hub, seen) = run(&parts, &cfg, &on_the_stream.url(), 1);
    assert!(
        seen.contains(&(TOTAL / 2, TOTAL)),
        "the stream's own prompt_progress became the bar: {seen:?}"
    );
    let bodies = on_the_stream.bodies();
    assert_eq!(bodies.len(), 1, "one round was sent: {bodies:?}");
    assert!(
        bodies[0].contains("\"return_progress\":true"),
        "a self-hosted door is asked for the progress: {}",
        bodies[0]
    );
    assert_eq!(
        on_the_stream.asked("/metrics.json"),
        0,
        "nothing polls a door whose stream carries the progress: {:?}",
        on_the_stream.paths()
    );
    assert_eq!(
        on_the_stream.asked("/slots"),
        0,
        "and nothing polls its slots either: {:?}",
        on_the_stream.paths()
    );
    assert!(
        guesses(&hub, 0).is_empty(),
        "a door that reports its own prefill is never guessed about: {:?}",
        guesses(&hub, 0)
    );

    // ── B. A silent stream and a llama.cpp `/slots`: polled, once the door is learned ────────
    let cfg = config(&scratch, "slots", "silent");
    let (_, first) = run(&parts, &cfg, &silent.url(), 1);
    // `readings` counts only what the DOOR said about itself, which is what these three sections are
    // about; the daemon's own guessed bar for the same round is `guesses`, and section E is about it.
    assert!(
        first.is_empty(),
        "a stream-progress door is not polled on its first round: {first:?}"
    );
    assert_eq!(
        silent.asked("/slots"),
        0,
        "nothing was asked while the stream was expected to answer: {:?}",
        silent.paths()
    );
    // The same door, learned: the next rounds ask its own endpoint instead.
    let cfg = config(&scratch, "slots-2", "silent");
    let (_, second) = run(&parts, &cfg, &silent.url(), 2);
    assert!(
        second.contains(&(TOTAL / 2, TOTAL)),
        "the slot's counters became the bar: {second:?}"
    );
    assert_eq!(
        silent.asked("/metrics.json"),
        0,
        "a llama.cpp door is never asked for sushi's endpoint: {:?}",
        silent.paths()
    );
    assert!(
        silent.asked("/slots") >= 1,
        "its own endpoint is the one polled: {:?}",
        silent.paths()
    );

    // ── C. sushi's shape, unchanged: a silent stream whose door answers `/metrics.json` ──────
    let cfg = config(&scratch, "metrics", "sushi");
    let (_, first) = run(&parts, &cfg, &metrics.url(), 1);
    assert!(
        first.is_empty(),
        "nothing to poll on the first round: {first:?}"
    );
    let cfg = config(&scratch, "metrics-2", "sushi");
    let (_, second) = run(&parts, &cfg, &metrics.url(), 2);
    assert!(
        second.contains(&(TOTAL / 2, TOTAL)),
        "the gauges became the bar, as they always did: {second:?}"
    );
    assert!(
        metrics.asked("/metrics.json") >= 1,
        "its gauges are the endpoint polled: {:?}",
        metrics.paths()
    );

    // ── D. sushi with every slot taken: the wait row says how many stand ahead of us ─────────
    // The first round is the one that learns this door answers `/metrics.json`; the second is the
    // wait. The gauges carry `requests_waiting: 3` and NO prefill counter, which is the whole of
    // what the door knows while it holds the request - and the bar must not start on it.
    let cfg = config(&scratch, "held", "held");
    let _ = run(&parts, &cfg, &held.url(), 1);
    // A second session on the SAME door: what was learned is the door's, not the session's.
    let cfg = config(&scratch, "held-2", "held");
    let (hub, second) = run(&parts, &cfg, &held.url(), 2);
    let said = depths(&hub, 0);
    assert!(
        said.iter().any(|(_, n)| *n == 3),
        "a door holding every slot says how many requests stand ahead: {said:?}"
    );
    assert!(
        said.iter().all(|(host, _)| host.starts_with("127.0.0.1:")),
        "the line names the door it was said by, as the wait row does: {said:?}"
    );
    assert!(
        second.is_empty(),
        "a queue depth is not a prefill bar - it counts requests, not tokens: {second:?}"
    );

    // ── E. The door that answers NOTHING: the bar the daemon guesses, and says it guesses ──────
    // The operator's case, at the scale of a stub: a self-hosted route that ignores
    // `return_progress` and serves no `/slots`, `/metrics` or `/metrics.json`. Before this, a round
    // on it was a silent screen for the whole prefill.
    let cfg = config(&scratch, "guess", "guess");
    let (hub, seen) = run(&parts, &cfg, &guessing.url(), 1);
    let first = guesses(&hub, 0);
    assert!(
        !first.is_empty(),
        "a door that says nothing about its prefill gets a bar anyway: {seen:?}"
    );
    assert!(
        first.iter().all(|f| f.total > 0 && f.processed <= f.total),
        "the guess is the prompt the session is sending, and never past it: {first:?}"
    );
    // No speed is known for a door this box has never read, so the bar knows where the prompt STARTS
    // and not where it is: `processed` stays on the cached prefix, which a head draws as `est. ?`.
    assert!(
        first
            .iter()
            .all(|f| f.processed == f.cache || f.processed == f.total),
        "a door never measured has no speed to advance a bar by: it sits on the cached prefix until \
         the first token says the prompt is whole: {first:?}"
    );
    // And the bar ENDS with the round's first token: the last frame a head read is the prompt whole,
    // not a guess stranded at 40% while the answer streams.
    assert!(
        first.last().is_some_and(|f| f.processed == f.total),
        "the first token closes the bar: {first:?}"
    );

    // The same door a round later, now that its own first byte has measured it: the bar MOVES. This
    // is the operator's second round on mia, where 140 000 tokens arrive at a speed the box has
    // already seen once.
    let cfg = config(&scratch, "guess-2", "guess");
    let (hub, _) = run(&parts, &cfg, &guessing.url(), 1);
    let again = guesses(&hub, 0);
    assert!(
        again
            .iter()
            .any(|f| f.processed > f.cache && f.processed < f.total),
        "the speed this door's own first byte taught moves the next round's bar: {again:?}"
    );
    // One probe for the door, not one per poll: the 404s are learned once and never asked again.
    for path in ["/slots", "/metrics.json", "/metrics"] {
        assert!(
            guessing.asked(path) <= 1,
            "{path} was asked {n} times over two rounds of a door that answers nothing",
            n = guessing.asked(path)
        );
    }
}
