//! R567: a switch that lands while no turn runs warms the new door's prompt cache in the
//! background - one capped request carrying the session's own prefix and transcript, recorded as
//! a warm-up and never as a turn; a cloud door is left alone.

use super::*;
use crate::harness::warm::CacheGap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        Scratch(p)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read_request(mut s: TcpStream) -> (String, String) {
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    let mut head_end = None;
    let mut want = 0usize;
    loop {
        match s.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
        if head_end.is_none()
            && let Some(at) = acc.windows(4).position(|w| w == b"\r\n\r\n")
        {
            head_end = Some(at);
            want = acc[..at]
                .split(|b| *b == b'\n')
                .find_map(|line| {
                    let line = String::from_utf8_lossy(line);
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
        }
        if let Some(at) = head_end
            && acc.len() - (at + 4) >= want
        {
            break;
        }
    }
    let text = String::from_utf8_lossy(&acc).into_owned();
    match head_end {
        Some(at) => (
            text[..at].lines().next().unwrap_or("").trim().to_string(),
            text[at + 4..].to_string(),
        ),
        None => (String::new(), text),
    }
}

fn write_sse(mut s: TcpStream, body: &str) {
    let _ = write!(
        s,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

fn answer(s: TcpStream, warm: bool) {
    let body = if warm {
        "data: {\"prompt_progress\":{\"total\":100,\"cache\":20,\"processed\":50,\"time_ms\":1}}\n\n\
         data: {\"choices\":[{\"delta\":{\"content\":\"w\"}}]}\n\n\
         data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n\
         data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"cached_tokens\":20,\"completion_tokens\":1}}\n\n\
         data: [DONE]\n\n"
    } else {
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n\
         data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
         data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":1}}\n\n\
         data: [DONE]\n\n"
    };
    write_sse(s, body);
}

#[derive(Clone)]
struct Rec {
    bodies: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    warm_seen: std::sync::Arc<AtomicBool>,
    release: std::sync::Arc<AtomicBool>,
    hold_warm: bool,
}

impl Rec {
    fn bodies(&self) -> Vec<serde_json::Value> {
        self.bodies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn door(hold_warm: bool) -> (u16, Rec) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().unwrap().port();
    let rec = Rec {
        bodies: Default::default(),
        warm_seen: Default::default(),
        release: Default::default(),
        hold_warm,
    };
    let held = rec.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let rec = held.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let (line, body) = read_request(stream.try_clone().expect("clone socket"));
                if body.is_empty() && line.starts_with("GET ") {
                    let resp = if line.starts_with("GET /props ") {
                        "{\"default_generation_settings\":{\"n_ctx\":32768}}"
                    } else {
                        "{}"
                    };
                    let status = if line.starts_with("GET /props ") {
                        "HTTP/1.1 200 OK"
                    } else {
                        "HTTP/1.1 404 Not Found"
                    };
                    let _ = write!(
                        stream,
                        "{status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                        resp.len()
                    );
                    return;
                }
                let v: serde_json::Value =
                    serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                let warm = v.get("max_tokens").and_then(|n| n.as_u64()) == Some(1);
                rec.bodies.lock().unwrap_or_else(|e| e.into_inner()).push(v);
                if warm {
                    rec.warm_seen.store(true, Ordering::SeqCst);
                    if rec.hold_warm {
                        let deadline = Instant::now() + Duration::from_secs(5);
                        while !rec.release.load(Ordering::SeqCst) && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
                answer(stream, warm);
            });
        }
    });
    (port, rec)
}

fn wait(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn providers(file: &std::path::Path, old: u16, new: u16, new_hosting: &str) {
    let file = file.join("providers.toml");
    std::fs::write(
        &file,
        format!(
            "[provider.old]\nprotocol = \"chat-completions\"\nkey = \"k\"\n\
             url = \"http://127.0.0.1:{old}/v1/chat/completions\"\nmodel = \"old-model\"\nwindow = 32768\n\n\
             [provider.selfy]\nprotocol = \"chat-completions\"\nkey = \"k\"\n\
             url = \"http://127.0.0.1:{new}/v1/chat/completions\"\nmodel = \"selfy-model\"\n\
             window = 32768\n{new_hosting}\n"
        ),
    )
    .unwrap();
}

fn config(dir: &Scratch, tag: &str, file: &std::path::Path) -> Config {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join(format!("{tag}.db")));
    cfg.session_id = format!("s-warm-{tag}");
    cfg.vocab_gguf = None;
    cfg.providers_file = Some(file.to_path_buf());
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.limit_retry_rounds = 0;
    cfg.auto_compact = false;
    at_always_ask(&mut cfg);
    cfg
}

fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    Harness::open(&parts, cfg.clone(), Hub::new(cfg.session_id.clone())).expect("the session opens")
}

fn on(name: &str, model: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(model.into()),
        api_key: None,
        thinking: false,
    }
}

fn switch_at_turn_end(h: &mut Harness, to: crate::config::ProviderConfig) {
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.set_provider(Some(to)).expect("the switch waits");
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    h.apply_pending_switch();
}

#[test]
fn a_switch_at_turn_end_warms_the_new_door_once_with_the_sessions_prompt() {
    let dir = Scratch::new("warm-switch");
    let (old_port, old) = door(false);
    let (new_port, new) = door(false);
    providers(&dir.0, old_port, new_port, "hosting = \"self\"\n");
    let mut cfg = config(&dir, "turn-end", &dir.0.join("providers.toml"));
    cfg.provider = Some(on("old", "old-model"));
    let mut h = open(&cfg);
    h.submit_operator("remember the prefix")
        .expect("the first turn");
    let before_items = h.session.items.clone();
    let before_ledger = h.session.ledger.len();

    switch_at_turn_end(&mut h, on("selfy", "selfy-model"));
    wait("the warm-up request", || !new.bodies().is_empty());
    let bodies = new.bodies();
    assert_eq!(bodies.len(), 1, "one warm-up request: {bodies:#?}");
    let warm = &bodies[0];
    assert_eq!(warm["max_tokens"], 1, "generation is capped at one token");
    let messages = warm["messages"].to_string();
    assert!(
        messages.contains("remember the prefix"),
        "the new door was sent the session's transcript: {messages}"
    );
    assert_eq!(
        h.session.items.len(),
        before_items.len(),
        "a warm-up appends nothing to the transcript"
    );
    assert_eq!(
        h.session.ledger.len(),
        before_ledger,
        "and spends no ledger rows"
    );
    wait("the warming progress", || {
        h.hub.retained().iter().any(|e| {
            matches!(
                &e.event,
                SessionEvent::Filling { what, done, total, .. }
                    if what == "warming selfy/selfy-model" && *done == 50 && *total == 100
            )
        })
    });
    wait("the warm warning", || {
        h.hub.retained().iter().any(|e| {
            matches!(
                &e.event,
                SessionEvent::Warning { code, detail, .. }
                    if code == "model_warm" && detail.contains("warm")
            )
        })
    });
    assert_eq!(old.bodies().len(), 1, "the old door saw only its turn");
    assert_eq!(
        new.bodies().len(),
        1,
        "exactly one warm-up before any prompt"
    );
}

#[test]
fn a_prompt_sent_during_the_warm_up_goes_out_at_once() {
    let dir = Scratch::new("warm-during");
    let (old_port, _old) = door(false);
    let (new_port, new) = door(true);
    providers(&dir.0, old_port, new_port, "hosting = \"self\"\n");
    let mut cfg = config(&dir, "during", &dir.0.join("providers.toml"));
    cfg.provider = Some(on("old", "old-model"));
    let mut h = open(&cfg);
    h.submit_operator("first").expect("the first turn");

    switch_at_turn_end(&mut h, on("selfy", "selfy-model"));
    wait("the warm-up to start", || {
        new.warm_seen.load(Ordering::SeqCst)
    });
    let t0 = Instant::now();
    h.submit_operator("ask now")
        .expect("the prompt runs at once");
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "the prompt waited behind the warm-up: {:?}",
        t0.elapsed()
    );
    let bodies = new.bodies();
    assert_eq!(bodies.len(), 2, "warm-up then the real prompt: {bodies:#?}");
    assert_eq!(bodies[0]["max_tokens"], 1, "the first is the warm-up");
    assert_ne!(bodies[1]["max_tokens"], 1, "the second is the turn");
    assert!(
        bodies[1]["messages"].to_string().contains("ask now"),
        "the real request carried the prompt: {}",
        bodies[1]["messages"]
    );
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        !h.hub.retained().iter().any(|e| matches!(
            &e.event,
            SessionEvent::Warning { code, .. } if code == "model_warm"
        )),
        "a cancelled warm-up must not say it warmed the door"
    );
    new.release.store(true, Ordering::SeqCst);
}

#[test]
fn a_fold_switch_warms_the_new_door_too() {
    let dir = Scratch::new("warm-fold");
    let (old_port, _old) = door(false);
    let (new_port, new) = door(false);
    providers(&dir.0, old_port, new_port, "hosting = \"self\"\n");
    let mut cfg = config(&dir, "fold", &dir.0.join("providers.toml"));
    cfg.provider = Some(on("old", "old-model"));
    let mut h = open(&cfg);
    h.submit_operator("first").expect("the first turn");
    h.pend_switch_at(
        Some(on("selfy", "selfy-model")),
        "selfy/selfy-model".into(),
        crate::harness::SwitchWhen::OnCompaction,
    );
    h.apply_a_switch_the_fold_brought();
    wait("the fold's warm-up", || !new.bodies().is_empty());
    let bodies = new.bodies();
    assert_eq!(bodies.len(), 1, "one warm-up on the fold: {bodies:#?}");
    assert_eq!(bodies[0]["max_tokens"], 1);
    assert!(
        bodies[0]["messages"].to_string().contains("first"),
        "the fold's warm-up carries the conversation: {}",
        bodies[0]["messages"]
    );
}

#[test]
fn a_cloud_door_gets_no_warm_up() {
    let dir = Scratch::new("warm-cloud");
    let (old_port, _old) = door(false);
    let (new_port, new) = door(false);
    providers(&dir.0, old_port, new_port, "");
    let mut cfg = config(&dir, "cloud", &dir.0.join("providers.toml"));
    cfg.provider = Some(on("old", "old-model"));
    let mut h = open(&cfg);
    h.submit_operator("first").expect("the first turn");
    h.set_provider(Some(on("selfy", "selfy-model")))
        .expect("the switch lands between turns");
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        new.bodies().is_empty(),
        "a metered cloud door is not warmed: {:?}",
        new.bodies()
    );
}

/// One door, with whatever cache keys the test wants written beside it.
fn held_door(dir: &std::path::Path, port: u16, cache_keys: &str) -> std::path::PathBuf {
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        format!(
            "[provider.held]\nprotocol = \"chat-completions\"\nkey = \"k\"\n\
             url = \"http://127.0.0.1:{port}/v1/chat/completions\"\nmodel = \"held-model\"\n\
             window = 32768\n{cache_keys}"
        ),
    )
    .unwrap();
    file
}

/// R742: the same request goes out again on a clock while the session waits past the door's TTL.
/// Nothing about the conversation moves: no item, no ledger row, no turn - only the door's cache
/// and the instrument row, which carries `keep-warm` so the two reasons are told apart.
#[test]
fn a_wait_past_the_ttl_holds_the_door_open_with_the_same_request() {
    let dir = Scratch::new("keep-warm");
    let (port, rec) = door(false);
    let file = held_door(
        &dir.0,
        port,
        "cache_ttl_s = 300\ncached_price_per_mille = 100\n",
    );
    let mut cfg = config(&dir, "held", &file);
    cfg.provider = Some(on("held", "held-model"));
    let mut h = open(&cfg);
    h.submit_operator("remember the prefix")
        .expect("the first turn");
    assert_eq!(rec.bodies().len(), 1, "the turn, and nothing else");
    // No wake at a known instant: there is no gap to hold a cache across.
    assert_eq!(h.keep_warm_check(), CacheGap::Nothing);
    h.nag_next = Some(Duration::from_secs(6 * 60));
    assert_eq!(
        h.keep_warm_check(),
        CacheGap::Hold(Duration::from_secs(270)),
        "a six-minute wait on a five-minute TTL is one keep, sent 90% into the TTL",
    );
    let items = h.session.items.len();
    let ledger = h.session.ledger.len();
    assert!(h.keep_warm_now(), "the keep goes out");
    wait("the keep-warm request", || rec.bodies().len() >= 2);
    let bodies = rec.bodies();
    assert_eq!(
        bodies[1]["max_tokens"], 1,
        "one token, as the switch's warm-up"
    );
    assert!(
        bodies[1]["messages"]
            .to_string()
            .contains("remember the prefix"),
        "the keep carries the session's own prefix: {}",
        bodies[1]["messages"]
    );
    wait("the keep-warm warning", || {
        h.hub.retained().iter().any(|e| {
            matches!(
                &e.event,
                SessionEvent::Warning { code, detail, .. }
                    if code == "model_warm" && detail.contains("keep-warm")
            )
        })
    });
    assert_eq!(h.session.items.len(), items, "a keep appends nothing");
    assert_eq!(h.session.ledger.len(), ledger, "and spends no ledger rows");
}

/// The same door and the same wait, priced by the record's own arithmetic: at a tenth of the
/// uncached rate, fifty-five minutes of keeps cost more than the one refill they would replace, so
/// the cache is not held. That answer is not silence - it names the gap the fold below is for.
#[test]
fn a_wait_too_long_for_the_doors_rates_is_left_to_lapse() {
    let dir = Scratch::new("keep-warm-costly");
    let (port, rec) = door(false);
    let file = held_door(
        &dir.0,
        port,
        "cache_ttl_s = 300\ncached_price_per_mille = 100\n",
    );
    let mut cfg = config(&dir, "costly", &file);
    cfg.provider = Some(on("held", "held-model"));
    let mut h = open(&cfg);
    h.submit_operator("remember the prefix")
        .expect("the first turn");
    h.nag_next = Some(Duration::from_secs(55 * 60));
    assert_eq!(
        h.keep_warm_check(),
        CacheGap::LeftToLapse {
            ttl: Duration::from_secs(300),
            wake_in: Duration::from_secs(55 * 60),
        },
    );
    assert_eq!(rec.bodies().len(), 1, "the pass sends no keep for this gap");
}

/// And that is the gap the fold is for. With the conversation over the bound it is folded NOW, while
/// the door still holds the prefix, so the wake reads a record instead of the whole conversation cold.
/// It is the ordinary fold (`/compact`'s), reported as every fold is, and the hub says why it ran.
/// Under the bound nothing happens: the wake's cold read is then the smaller of the two costs.
#[test]
fn a_gap_the_keeps_cannot_pay_for_is_folded_while_the_prefix_is_cached() {
    let dir = Scratch::new("cold-wake-fold");
    let (port, rec) = door(false);
    let file = held_door(
        &dir.0,
        port,
        "cache_ttl_s = 300\ncached_price_per_mille = 100\n",
    );
    let mut cfg = config(&dir, "fold", &file);
    cfg.provider = Some(on("held", "held-model"));
    // The fixture stands automatic compaction down for the warm-up tests; the fold is its door.
    // And the window is the one the door would report on `/models`, which this fixture never asks.
    cfg.auto_compact = true;
    cfg.context_window = Some(262_144);
    let mut h = open(&cfg);
    h.submit_operator("remember the prefix")
        .expect("the first turn");
    let (ttl, wake) = (Duration::from_secs(300), Duration::from_secs(55 * 60));
    let transcript = h.transcript_id().to_string();
    // The door's own premises, each one a refusal if false.
    assert!(h.cfg.auto_compact, "automatic compaction is on");
    assert!(
        h.cfg.planning_window().is_some(),
        "a window is known to plan a fold inside"
    );
    assert!(h.measure_resident().tokens >= 1, "something is resident");
    assert!(
        !h.cold_wake_fold(300_000, ttl, wake),
        "under the bound the transcript is left alone"
    );
    assert_eq!(rec.bodies().len(), 1);
    assert_eq!(h.transcript_id(), transcript);

    assert!(
        h.cold_wake_fold(1, ttl, wake),
        "over the bound the fold runs"
    );
    assert_ne!(
        h.transcript_id(),
        transcript,
        "a fold is a fork onto a transcript of its own"
    );
    let said = |code: &str| {
        h.hub
            .retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning {
                    code: c, detail, ..
                } if c == code => Some(detail.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let announced = said("compacting");
    assert!(
        announced.iter().any(|d| d.contains("cold prefill")),
        "the announcement says why: {announced:?}"
    );
    assert!(
        !said("compacted").is_empty(),
        "and the fold is reported as every fold is"
    );
    assert!(
        rec.bodies().len() >= 2,
        "the door that holds the prefix was asked for the record"
    );
    assert_ne!(
        rec.bodies()[1]["max_tokens"],
        1,
        "the ask is the summary, not a keep"
    );
}

/// `keep_warm = false` on the door ends it whatever the numbers say, and a door with no
/// `cache_ttl_s` and no record is never held open.
#[test]
fn a_door_the_operator_said_no_to_holds_nothing_open() {
    let dir = Scratch::new("keep-warm-off");
    let (port, rec) = door(false);
    let file = held_door(
        &dir.0,
        port,
        "cache_ttl_s = 300\ncached_price_per_mille = 100\nkeep_warm = false\n",
    );
    let mut cfg = config(&dir, "off", &file);
    cfg.provider = Some(on("held", "held-model"));
    let mut h = open(&cfg);
    h.submit_operator("remember the prefix")
        .expect("the first turn");
    h.nag_next = Some(Duration::from_secs(6 * 60));
    assert_eq!(h.keep_warm_check(), CacheGap::Nothing);
    assert_eq!(rec.bodies().len(), 1);

    // And the same door with no TTL written: silence is kept as silence.
    let dir = Scratch::new("keep-warm-silent");
    let (port, rec) = door(false);
    let file = held_door(&dir.0, port, "");
    let mut cfg = config(&dir, "silent", &file);
    cfg.provider = Some(on("held", "held-model"));
    let mut h = open(&cfg);
    h.submit_operator("remember the prefix")
        .expect("the first turn");
    h.nag_next = Some(Duration::from_secs(6 * 60));
    assert_eq!(h.keep_warm_check(), CacheGap::Nothing);
    assert_eq!(rec.bodies().len(), 1);
}
