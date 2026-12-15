//! One `[limit]` row per park episode, and the plan's own reset before any guess (R561).
//!
//! A session parked on a refusal that named no reset was re-asked at the same guessed minute for
//! hours, and each wake appended a row saying the limit had `lifted`: 68 rows in one arangodb1
//! session, about 400 of them inside a single refused request. Here the door's own usage endpoint
//! is asked before anything is guessed, a refused re-ask backs the next one out to the step list's
//! cap, and the transcript gains ONE row per episode - said only once the provider has taken the
//! work, unless the provider itself named the instant.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::Parts;
use letibot_harnessd::restart::LIMIT_EPISODE_OVER;
use letibot_harnessd::sessions::Sessions;
use letibot_sessionlog::registry::Registry;
use letibot_transcript::TranscriptItem;

mod support;

/// The answer a stub gives when it answers at all. A marker, so the row can be found.
const ANSWER: &str = "the-turn-went-through";
const PROMPT: &str = "say hello";

/// The clock the no-kimi scenarios start at, Unix millis.
const T0: u64 = 1_794_000_000_000;

/// A park's jitter is drawn per episode, so a park's length is a range, not a number.
const JITTER_MEAN: u64 = 2_000;

fn jittered(base: u64) -> std::ops::RangeInclusive<u64> {
    let span = JITTER_MEAN * letibot_http::retry::JITTER_PERCENT / 100;
    (base + JITTER_MEAN - span)..=(base + JITTER_MEAN + span)
}

/// The environment and `providers.toml` are process-wide, and every scenario writes its own: one
/// at a time, or a second `XDG_CONFIG_HOME` points every test at somebody else's stubs.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    letibot_harnessd::harness::forget_daemon_wide_limits();
    guard
}

/// A 429 that names nothing the harness can park on as a fact: no clock, no window. The only
/// instant is the `Retry-After` header - a wait of seconds, not the instant a limit ends - and a
/// park on it is a guess. This is the arangodb1 shape.
const NO_RESET_BODY: &str =
    "{\"error\":{\"message\":\"Rate limit reached\",\"type\":\"rate_limit_error\"}}";

/// Kimi's 5-hour refusal, verbatim: the window it closed, and no instant.
const KIMI_LIMIT_BODY: &str = "{\"error\":{\"message\":\"You've reached your 5-hour usage limit. \
                                Your quota will reset when the current 5-hour window ends. To \
                                continue now, purchase extra usage or upgrade your plan: \
                                https://www.kimi.com/settings/subscription?tab=quota\",\
                                \"type\":\"rate_limit_reached_error\"}}";

/// The plan's usage report with the 5-hour window spent, verbatim, and with room again.
const USAGES_5H: &str = r#"{"limits":[{"window":{"duration":300,"timeUnit":"TIME_UNIT_MINUTE"},"detail":{"limit":"100","used":"100","resetTime":"2026-11-14T01:07:08.146515Z"}}],"usages":{"limit_5h":{"used_ratio":1,"reset_time":"2026-11-14T01:07:07Z"},"limit_month_total":{"used_ratio":0.1688,"reset_time":"2026-12-13T00:07:40Z"},"limit_month_code":{"used_ratio":0.1688,"reset_time":"2026-12-13T00:07:40Z"}}}"#;
const USAGES_ROOM: &str =
    r#"{"usages":{"limit_5h":{"used_ratio":0.4,"reset_time":"2026-11-14T06:07:07Z"}}}"#;

/// 2026-11-14T01:07:07Z, in millis; the Kimi scenarios' clock is three hours into that window.
const RESET_5H: u64 = 1_794_618_427_000;
const KIMI_NOW: u64 = RESET_5H - 3 * 3_600_000;

/// What a door does with one POST.
#[derive(Clone)]
enum Act {
    /// A `429` whose only instant is a `Retry-After` header, and a body that names nothing.
    Wait(u64),
    /// A `429` with a `Retry-After` header AND this body - Kimi's, which names its window and no
    /// clock. The header is the lie, the body the truth that the plan can complete.
    WaitWith(u64, &'static str),
    /// One text answer, all at once.
    Answer,
}

/// A loopback door: each POST takes the next act (the last repeats for ever), each
/// `GET /coding/v1/usages` takes the next report (the last repeats), and any other GET is the
/// prefill watch, answered with a 404 so it stops asking. `Clone` shares the recorders.
#[derive(Clone)]
struct Door {
    port: u16,
    /// The conversation bodies, in order. What a re-ask SENT is this file's subject.
    posts: Arc<Mutex<Vec<String>>>,
    /// The request lines of the usage GETs, with the `Authorization` beside each.
    gets: Arc<Mutex<Vec<String>>>,
}

impl Door {
    /// The conversation bodies the door took, in order.
    fn sent(&self) -> Vec<String> {
        self.posts.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// How many times the plan's endpoint was read.
    fn plan_reads(&self) -> usize {
        self.gets.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

fn door(acts: &'static [Act], usages: &'static [&'static str]) -> Door {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral port");
    let port = listener.local_addr().unwrap().port();
    let posts: Arc<Mutex<Vec<String>>> = Default::default();
    let gets: Arc<Mutex<Vec<String>>> = Default::default();
    let (record_posts, record_gets) = (posts.clone(), gets.clone());
    std::thread::spawn(move || {
        let mut n = 0usize;
        let mut u = 0usize;
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && s.read(&mut byte).is_ok_and(|k| k == 1) {
                head.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let line = head.lines().next().unwrap_or_default().to_string();
            let auth = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                .unwrap_or_default()
                .trim()
                .to_string();
            let body = if line.starts_with("POST ") {
                let len: usize = head
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|l| l.split(':').nth(1))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                let mut rest = vec![0u8; len];
                let _ = s.read_exact(&mut rest);
                String::from_utf8_lossy(&rest).into_owned()
            } else {
                String::new()
            };
            if line.starts_with("GET ") {
                // Only the plan's endpoint is a question this door answers; anything else is a
                // watch probing a server that has no such route.
                if !line.starts_with("GET /coding/v1/usages ") {
                    let _ = support::stub::answer_probe(s);
                    continue;
                }
                record_gets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(format!("{line}| {auth}"));
                let payload = usages[u.min(usages.len() - 1)].to_string();
                u += 1;
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = s.flush();
                continue;
            }
            record_posts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(body);
            let act = acts[n.min(acts.len() - 1)].clone();
            n += 1;
            let (head, payload) = match act {
                Act::Wait(secs) => (
                    format!(
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {secs}\r\n\
                         Content-Type: application/json\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        NO_RESET_BODY.len()
                    ),
                    NO_RESET_BODY.to_string(),
                ),
                Act::WaitWith(secs, body) => (
                    format!(
                        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: {secs}\r\n\
                         Content-Type: application/json\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        body.len()
                    ),
                    body.to_string(),
                ),
                Act::Answer => (
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                        .to_string(),
                    format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{ANSWER}\"}}}}]}}\n\n\
                         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
                         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":50,\"completion_tokens\":4}}}}\n\n\
                         data: [DONE]\n\n"
                    ),
                ),
            };
            let _ = write!(s, "{head}{payload}");
            let _ = s.flush();
        }
    });
    Door { port, posts, gets }
}

/// A scratch config home for this process, so no scenario can read or write the operator's
/// `providers.toml`.
fn scratch_home(tag: &str) -> std::path::PathBuf {
    let root = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-note-once-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(root.join("letibot")).expect("the scratch config dir");
    // SAFETY: this binary's scenarios run in sequence on this thread, and nothing reads the
    // environment concurrently with these calls.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &root);
        std::env::set_var("XDG_DATA_HOME", &root);
        std::env::remove_var("GLM_API_KEY");
        std::env::remove_var("DEEPSEEK_API_KEY");
        std::env::remove_var("KIMI_API_KEY");
        std::env::remove_var("KIMI_CODE_API_KEY");
    }
    root
}

/// A config for one scenario, on the box's own vocabulary, pointing at one loopback door. The
/// retry ladder is off: these scenarios are about the LIMIT and its parks, not the rungs behind.
fn config(
    scratch: &std::path::Path,
    gguf: &std::path::Path,
    tag: &str,
    here: (&str, &str),
    at: u64,
) -> (Config, Arc<std::sync::atomic::AtomicU64>) {
    let ws = scratch.join(format!("ws-{tag}"));
    std::fs::create_dir_all(&ws).expect("the workspace");
    let mut cfg = Config::for_this_box(&ws);
    cfg.web_search = None;
    cfg.permission = Vec::new();
    cfg.dialect = letibot_harnessd::dialect::Dialect::Qwen;
    cfg.vocab_gguf = Some(gguf.to_path_buf());
    cfg.session_id = format!("note-{tag}");
    cfg.socket = scratch.join(format!("{tag}.sock"));
    cfg.store = Some(scratch.join(format!("{tag}.db")));
    cfg.provider = Some(letibot_harnessd::config::ProviderConfig {
        name: here.0.to_string(),
        model: Some(here.1.to_string()),
        api_key: None,
        thinking: false,
    });
    cfg.fallback = Vec::new();
    cfg.http_retries = 0;
    cfg.limit_retry_wait = Duration::from_millis(20);
    cfg.limit_retry_rounds = 2;
    cfg.endpoint_waits = Vec::new();
    let (clock, handle) = letibot_harnessd::config::LimitClock::fixed(at);
    cfg.limit_clock = clock;
    (cfg, handle)
}

/// One session of one scenario, opened.
fn open<'a>(parts: &'a Parts, cfg: Config) -> (Sessions<'a>, Arc<letibot_sessionlog::Hub>, String) {
    let id = cfg.session_id.clone();
    let registry = Registry::new();
    registry
        .create(id.clone(), "", Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let sessions = Sessions::open_first(parts, cfg, registry.clone()).expect("the session opens");
    let hub = registry.get(&id).expect("the session is in the registry");
    (sessions, hub, id)
}

/// Every `[limit]` row the transcript holds, in order.
fn limit_rows(sessions: &Sessions<'_>, id: &str) -> Vec<String> {
    sessions
        .harness_of(id)
        .expect("open")
        .items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Agent,
                parts,
            } => parts.iter().find_map(|p| match p {
                letibot_transcript::UserPart::Text { text } if text.starts_with("[limit] ") => {
                    Some(text.clone())
                }
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

/// Is the stub's answer a row yet - the proof a turn finished.
fn answered(hub: &letibot_sessionlog::Hub) -> bool {
    hub.snapshot()
        .items
        .iter()
        .filter_map(|i| i.item.as_ref())
        .any(|i| matches!(i, TranscriptItem::Assistant { text, .. } if text.contains(ANSWER)))
}

/// Every warning of one code the daemon published, in order.
fn said(hub: &letibot_sessionlog::Hub, code: &str) -> Vec<String> {
    hub.snapshot()
        .warnings
        .into_iter()
        .filter(|w| w.code == code)
        .map(|w| w.detail)
        .collect()
}

/// The park this session is sitting on: when it is asked again, the instant it waits for, and
/// whether the provider stated that instant.
fn parked(sessions: &Sessions<'_>, id: &str) -> (u64, u64, bool) {
    let park = sessions
        .harness_of(id)
        .expect("open")
        .limit_park()
        .expect("the session is parked")
        .clone();
    (park.until_ms, park.reset_ms, park.stated)
}

/// A `Retry-After` header on a WINDOW limit is a wait of seconds, not the instant the window
/// lifts, and it used to shut the plan out entirely. Kimi's refusal names its 5-hour window and no
/// clock, and its plan reports the window's `resetTime`; the park is that instant even when the
/// door also sent `Retry-After: 60`. This is the arangodb1 session: parked a minute at a time for
/// hours while the same door said the window reset three hours out.
#[test]
fn a_retry_after_header_does_not_outrank_the_reset_the_plan_reports() {
    let _alone = alone();
    let Some(gguf) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let scratch = scratch_home("header-vs-plan");
    let door = door(&[Act::WaitWith(60, KIMI_LIMIT_BODY)], &[USAGES_5H]);
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "[kimi-code]\nkey = \"sk-test\"\n\
             url = \"http://127.0.0.1:{}/coding/v1/chat/completions\"\n",
            door.port
        ),
    )
    .expect("the config file");
    let (mut cfg, _clock) = config(
        &scratch,
        &gguf,
        "header-vs-plan",
        ("kimi-code", "k3.1-pro"),
        KIMI_NOW,
    );
    // Probing off: this scenario is about WHICH instant the park is on, not how often it asks.
    cfg.limit_probe = Vec::new();
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let (mut sessions, _hub, id) = open(&parts, cfg);

    sessions
        .submit_operator(&id, PROMPT)
        .expect_err("a limit is not an answer");
    let (until, reset, stated) = parked(&sessions, &id);
    assert!(
        jittered(RESET_5H).contains(&reset),
        "the plan's `resetTime`, not the header's minute: {reset}"
    );
    assert!(
        until > KIMI_NOW + 600_000,
        "a park a few minutes out is the bug, not the answer: {until}"
    );
    assert!(
        stated,
        "the plan said the instant, so the park may say it too: {until} {reset}"
    );
    assert_eq!(
        limit_rows(&sessions, &id),
        Vec::<String>::new(),
        "a park writes no transcript row of its own"
    );
    assert_eq!(door.plan_reads(), 1, "the plan was asked once");
}

/// The brief's case: a door with no usage endpoint, refusing with an instant nobody stated. The
/// asks back off along `limit_probe` to its cap; nothing is written while the guessing goes on;
/// the transcript gains exactly one row, after the door took the work, and no request between the
/// parks carried a limit row at all.
#[test]
fn a_limit_that_names_no_reset_backs_off_and_says_exactly_one_row() {
    let _alone = alone();
    let Some(gguf) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let scratch = scratch_home("note-once");
    let door = door(
        &[
            Act::Wait(60),
            Act::Wait(60),
            Act::Wait(60),
            Act::Wait(60),
            Act::Wait(60),
            Act::Answer,
        ],
        &[USAGES_ROOM],
    );
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "[glm]\nkey = \"sk-test\"\nurl = \"http://127.0.0.1:{}/v1/chat/completions\"\n",
            door.port
        ),
    )
    .expect("the config file");
    let (mut cfg, handle) = config(&scratch, &gguf, "note-once", ("glm", "glm-5.3"), T0);
    let min = |n: u64| Duration::from_secs(n * 60);
    // The backoff's schedule; its LAST entry is the cap the interval grows to.
    cfg.limit_probe = vec![min(1), min(2), min(4), min(8)];
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let (mut sessions, hub, id) = open(&parts, cfg);

    sessions
        .submit_operator(&id, PROMPT)
        .expect_err("a limit is not an answer");
    let (until, _reset, stated) = parked(&sessions, &id);
    assert!(
        jittered(T0 + 60_000).contains(&until),
        "the first park respects the instant the header gave: {until}"
    );
    assert!(
        !stated,
        "a bare `Retry-After` states nothing about when the limit ends: {until}"
    );
    let mut at = until;
    let mut asked = 1;
    for step in [2u64, 4, 8, 8] {
        handle.store(at, Ordering::SeqCst);
        assert!(
            sessions.harness_of(&id).expect("open").limit_park_due(at),
            "the park is due at its own instant"
        );
        // A refused ask comes back parked, and the count is a turn taken up AND answered - the
        // proof the ask went out is the door's own record.
        sessions.resume_due_limits();
        asked += 1;
        assert_eq!(door.sent().len(), asked, "one request per ask, no more");
        let (next, _reset, _stated) = parked(&sessions, &id);
        assert!(
            jittered(at + step * 60_000).contains(&next),
            "a refused ask moves the next one to step {step}: {next} from {at}"
        );
        assert_eq!(
            limit_rows(&sessions, &id),
            Vec::<String>::new(),
            "a refused re-ask adds no row and changes nothing in the transcript"
        );
        at = next;
    }

    handle.store(at, Ordering::SeqCst);
    assert_eq!(sessions.resume_due_limits(), 1, "the last ask");
    assert!(
        answered(&hub),
        "the door took the work: {:?}",
        said(&hub, "limit_resumed")
    );
    let rows = limit_rows(&sessions, &id);
    assert_eq!(rows.len(), 1, "exactly one row for the episode: {rows:?}");
    assert!(
        rows[0].starts_with(LIMIT_EPISODE_OVER),
        "the row is the episode's record, not a claim that anything lifted: {}",
        rows[0]
    );
    assert!(
        !rows[0].contains("lifted"),
        "a reset nobody stated is never called lifted: {}",
        rows[0]
    );
    assert_eq!(said(&hub, "limit_cleared_early"), Vec::<String>::new());
    // And the conversation the door saw never carried a limit row: the asks were the same
    // request, not the request plus a new claim each time.
    for (i, body) in door.sent().iter().enumerate() {
        assert!(
            !body.contains("[limit]"),
            "ask {} carried a limit row in its body",
            i + 1
        );
    }
    // The record row is said AFTER the answer and must not read as re-opening the turn.
    assert!(
        letibot_harnessd::restart::open_turn_began(sessions.harness_of(&id).expect("open").items())
            .is_none(),
        "a finished session is not read as mid-turn by its own record row"
    );
}

/// A probe should be cheap: at a park's wake the door's usage endpoint is a small GET, and one
/// that still reports the window spent parks the turn again instead of re-sending the whole
/// conversation to be refused. The turn goes out when the plan says there is room.
#[test]
fn a_wake_asks_the_plan_and_holds_the_turn_rather_than_resending_it() {
    let _alone = alone();
    let Some(gguf) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let scratch = scratch_home("cheap-probe");
    let door = door(
        &[Act::WaitWith(60, KIMI_LIMIT_BODY), Act::Answer],
        // The park's ask, the wake's cheap question - both still spent - then room.
        &[USAGES_5H, USAGES_5H, USAGES_ROOM],
    );
    std::fs::write(
        scratch.join("letibot/providers.toml"),
        format!(
            "[kimi-code]\nkey = \"sk-test\"\n\
             url = \"http://127.0.0.1:{}/coding/v1/chat/completions\"\n",
            door.port
        ),
    )
    .expect("the config file");
    let (mut cfg, handle) = config(
        &scratch,
        &gguf,
        "cheap-probe",
        ("kimi-code", "k3.1-pro"),
        KIMI_NOW,
    );
    let min = |n: u64| Duration::from_secs(n * 60);
    cfg.limit_probe = vec![min(2)];
    let parts = Parts::load(&cfg).expect("the vocabulary loads");
    *parts.mode_store.write().unwrap() = letibot_harnessd::modes::ModeStore::default();
    let (mut sessions, hub, id) = open(&parts, cfg);

    sessions
        .submit_operator(&id, PROMPT)
        .expect_err("a limit is not an answer");
    let (until, reset, _stated) = parked(&sessions, &id);
    assert!(
        jittered(RESET_5H).contains(&reset),
        "the park is the plan's instant: {reset}"
    );
    let first_reads = door.plan_reads();

    // The early re-try comes round while the plan still says the window is spent.
    handle.store(until, Ordering::SeqCst);
    assert!(
        sessions
            .harness_of(&id)
            .expect("open")
            .limit_park_due(until),
        "the ask is due - it is held by the plan, not by the clock"
    );
    assert_eq!(
        sessions.resume_due_limits(),
        0,
        "the plan answered the question and said: still spent"
    );
    assert_eq!(
        door.sent().len(),
        1,
        "the conversation was NOT sent again to be refused"
    );
    assert_eq!(
        door.plan_reads(),
        first_reads + 1,
        "the cheap question is one GET on the plan's endpoint"
    );
    assert!(
        !said(&hub, "limit_park_held").is_empty(),
        "the operator is told the turn was held, not sent"
    );
    let (held, _reset, _stated) = parked(&sessions, &id);
    assert!(
        held > until,
        "held, and asked again later: {until} then {held}"
    );
    assert_eq!(
        limit_rows(&sessions, &id),
        Vec::<String>::new(),
        "holding a turn writes nothing to the transcript"
    );

    // The plan says there is room now: the parked turn goes out, and the door answers it.
    handle.store(held, Ordering::SeqCst);
    assert_eq!(
        sessions.resume_due_limits(),
        1,
        "the plan said there was room, so the turn goes out"
    );
    assert_eq!(door.sent().len(), 2, "one ask, taken");
    assert!(
        answered(&hub),
        "{}",
        said(&hub, "limit_resumed").join(" / ")
    );
    // One row for the whole episode, and it is the wake's notice - said once, before the ask that
    // the plan had just cleared the way for.
    let rows = limit_rows(&sessions, &id);
    assert_eq!(rows.len(), 1, "one row per episode: {rows:?}");
    assert!(
        rows[0].contains("asked again"),
        "the row says the turn was asked again, which is what happened: {}",
        rows[0]
    );
}
