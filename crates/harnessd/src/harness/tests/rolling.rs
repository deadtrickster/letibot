//! Rolling compaction L1: chunk records written in pauses, and a wall that composes its base from
//! them with no summary turn. No GGUF: the byte vocabulary and a fake door.

use super::*;

use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Scratch(PathBuf);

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

/// What the fake door was asked.
#[derive(Default)]
struct Asked {
    chunk_requests: AtomicUsize,
    summary_turns: AtomicUsize,
    live_rounds: AtomicUsize,
    /// The chunk requests' items and tails, for the alignment check.
    chunk_bodies: Mutex<Vec<(usize, usize)>>,
}

/// A door that answers a chunk instruction with a record naming every identifier the conversation
/// holds, today's summary turn with a short record, and a live round with `done`. `slow` makes a
/// chunk request wait until it is told to stop.
struct Door {
    asked: Arc<Asked>,
    slow: bool,
    /// Records that name nothing, and live rounds that go on using `/src/part_0.rs`: a gap the
    /// re-ask does not close.
    thin: bool,
}

fn completion(text: &str, prompt_tokens: u64) -> letibot_backend::Completion {
    letibot_backend::Completion {
        text: text.into(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish: letibot_backend::Finish::Stop,
        cost: letibot_backend::TurnCost {
            meter: letibot_backend::Meter::Metered,
            prompt_tokens,
            cached_tokens: prompt_tokens * 9 / 10,
            generated_tokens: 20,
            wall_ms: 1,
            micros_usd: None,
        },
        raw_usage: None,
        thoughts: Vec::new(),
    }
}

impl letibot_backend::MessagesBackend for Door {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "glm"
    }
    fn model(&self) -> &str {
        "glm-5.3"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        // About four bytes a token, so the session's measured ratio is a real one.
        let prompt_tokens = (req.system.len()
            + req.tools_json.iter().map(String::len).sum::<usize>()
            + req
                .items
                .iter()
                .chain(req.tail.iter())
                .map(|i| letibot_sessionlog::view::body_of(i).len())
                .sum::<usize>()) as u64
            / 4;
        let chunk = req
            .tail
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("Write a record of part"));
        if chunk {
            self.asked.chunk_requests.fetch_add(1, Ordering::SeqCst);
            self.asked
                .chunk_bodies
                .lock()
                .unwrap()
                .push((req.items.len(), req.tail.len()));
            if self.slow {
                for _ in 0..1000 {
                    if on_delta(&letibot_backend::Delta::Idle) == letibot_backend::StreamFlow::Stop
                    {
                        return Err(letibot_backend::BackendError::Aborted);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            if self.thin {
                return Ok(completion(
                    "## Decisions\n- keep going\n## Established\n## Unresolved\n## Failed\n## Files\n",
                    prompt_tokens,
                ));
            }
            let mut ids: Vec<String> = Vec::new();
            for item in req.items {
                for id in
                    letibot_turn::fidelity::identifiers(&letibot_sessionlog::view::body_of(item))
                {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            let record = format!(
                "## Decisions\n- keep going\n## Established\n{}\n## Unresolved\n## Failed\n## Files\n",
                ids.iter()
                    .map(|i| format!("- {i}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            return Ok(completion(&record, prompt_tokens));
        }
        let summary = req
            .items
            .iter()
            .any(|i| letibot_sessionlog::view::body_of(i).contains("Do not call tools"));
        if summary {
            self.asked.summary_turns.fetch_add(1, Ordering::SeqCst);
            return Ok(completion(
                "## Objective\n- a record of the work so far\n",
                prompt_tokens,
            ));
        }
        self.asked.live_rounds.fetch_add(1, Ordering::SeqCst);
        on_delta(&letibot_backend::Delta::Text("x".into()));
        let said = if self.thin {
            "checked /src/part_0.rs again"
        } else {
            "done"
        };
        Ok(completion(said, prompt_tokens))
    }
}

fn session(dir: &Scratch, id: &str, slow: bool) -> (Harness, Arc<Asked>) {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.logs_root = Some(dir.0.join("logs"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.http_retries = 0;
    cfg.context_window = Some(200_000);
    cfg.auto_compact = false;
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let mut h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    let asked = Arc::new(Asked::default());
    h.provider = Some(Box::new(Door {
        asked: asked.clone(),
        slow: false,
        thin: false,
    }));
    h.rolling_set_door(Arc::new(Door {
        asked: asked.clone(),
        slow,
        thin: false,
    }));
    (h, asked)
}

/// `n` operator turns of about 8 KB each, every one naming its own file.
fn talk(h: &mut Harness, from: usize, n: usize) {
    for i in from..from + n {
        let text = format!(
            "step {i}: look at /src/part_{i}.rs and keep the operator rule {i}. {}",
            "the quick brown fox jumps over the lazy dog. ".repeat(180)
        );
        h.submit_as_a_normal_session(Speaker::Operator, &text)
            .expect("the turn runs");
    }
}

/// The red-first case: with chunk records stored, the wall's fold is composed from them and runs
/// no summary turn; the base opens on the frozen segments and the facts item, then the tail.
#[test]
fn a_wall_with_stored_chunks_folds_with_no_summary_turn() {
    let dir = Scratch::new("rc-l1-wall");
    let (mut h, asked) = session(&dir, "s-rc-wall", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    let caught = h.rolling_catch_up();
    assert!(caught.written >= 2, "chunks were written: {caught:?}");
    assert_eq!(caught.refused, 0, "{caught:?}");
    assert!(asked.chunk_requests.load(Ordering::SeqCst) >= 2);

    let before = h.items().len();
    let ((), got) = letibot_metrics::capture(|| {
        h.compact().expect("the wall folds");
    });
    let swapped = h.items().to_vec();
    assert_eq!(
        asked.summary_turns.load(Ordering::SeqCst),
        0,
        "no summary turn ran at the wall"
    );
    let items = &swapped;
    assert!(items.len() < before, "{} -> {}", before, items.len());
    let head = letibot_turn::chunks::head(items);
    assert_eq!(
        head.segments, caught.written,
        "one frozen segment per chunk"
    );
    assert!(
        matches!(&items[head.raw_from], TranscriptItem::User { .. }),
        "the raw tail opens on an exchange: {:?}",
        items[head.raw_from]
    );
    assert!(matches!(
        &items[0],
        TranscriptItem::System { text, .. } if text.starts_with("Summary of an earlier part of this conversation (part 1).")
    ));
    assert!(
        !got.iter().any(|e| e.kind == letibot_metrics::kind::SWAP),
        "the swap's row waits for the rounds after it"
    );
    // Ten rounds later the row is written, with what those rounds did again.
    let ((), got) = letibot_metrics::capture(|| talk(&mut h, 24, 10));
    let swaps: Vec<_> = got
        .iter()
        .filter(|e| e.kind == letibot_metrics::kind::SWAP)
        .collect();
    assert_eq!(swaps.len(), 1, "{swaps:#?}");
    assert_eq!(swaps[0].outcome.as_deref(), Some("cold"));
    assert_eq!(swaps[0].get("rounds"), Some(&10u64.into()));
    assert_eq!(swaps[0].get("repeat_calls"), Some(&0u64.into()));
}

/// The cheap online signs of a record that hid something: a file read again, a call made again.
#[test]
fn the_rounds_after_a_swap_count_rereads_and_repeated_calls() {
    use crate::harness::rolling::watch_counts;
    use std::collections::HashSet;
    let call = |name: &str, args: &str| TranscriptItem::Assistant {
        text: String::new(),
        tool_calls: vec![letibot_transcript::ToolCall {
            id: "c".into(),
            name: name.into(),
            arguments: args.into(),
        }],
        truncated: false,
    };
    let files: HashSet<String> = ["/src/a.rs".to_string()].into();
    let calls: HashSet<String> = ["bash\u{0}{\"command\":\"cargo test\"}".to_string()].into();
    let after = vec![
        call("read", r#"{"path":"/src/a.rs"}"#),
        call("bash", r#"{"command":"cargo test"}"#),
        call("bash", r#"{"command":"sed -n 1,9p /src/a.rs"}"#),
        call("read", r#"{"path":"/src/b.rs"}"#),
    ];
    assert_eq!(watch_counts(&after, &files, &calls), (4, 2, 1));
    let many: Vec<TranscriptItem> = (0..15)
        .map(|_| call("read", r#"{"path":"/src/a.rs"}"#))
        .collect();
    assert_eq!(
        watch_counts(&many, &files, &calls).0,
        10,
        "ten rounds at most"
    );
}

/// The default: with the switch off, chunk records are ignored and the wall runs today's fold.
#[test]
fn with_the_switch_off_the_wall_folds_as_today() {
    let dir = Scratch::new("rc-l1-off");
    let (mut h, asked) = session(&dir, "s-rc-off", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    assert!(h.rolling_catch_up().written >= 2);
    h.rolling_force(false);
    h.compact().expect("the wall folds");
    assert_eq!(asked.summary_turns.load(Ordering::SeqCst), 1);
    assert!(
        !letibot_turn::chunks::is_segment(&h.items()[0])
            || {
                // Today's record is itself a fold record, which a later rolling swap carries frozen.
                matches!(&h.items()[0], TranscriptItem::System { text, .. } if text.starts_with("Earlier conversation is replaced"))
            }
    );
}

/// A second swap keeps the first swap's segments byte for byte and appends after them: the door
/// re-prefills from the first new segment on.
#[test]
fn a_second_swap_appends_after_the_first_swaps_segments() {
    let dir = Scratch::new("rc-l1-twice");
    let (mut h, _asked) = session(&dir, "s-rc-twice", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    assert!(h.rolling_catch_up().written >= 2);
    h.compact().expect("the first swap");
    let first = letibot_turn::chunks::head(h.items());
    let frozen: Vec<TranscriptItem> = h.items()[..first.segments].to_vec();

    talk(&mut h, 24, 24);
    let caught = h.rolling_catch_up();
    assert!(caught.written >= 2, "{caught:?}");
    h.compact().expect("the second swap");
    let items = h.items();
    let second = letibot_turn::chunks::head(items);
    assert!(second.segments > first.segments);
    assert_eq!(
        &items[..first.segments],
        &frozen[..],
        "the earlier segments are byte-identical"
    );
    let numbers: Vec<String> = items[..second.segments]
        .iter()
        .map(|i| match i {
            TranscriptItem::System { text, .. } => text[..70.min(text.len())].to_string(),
            _ => String::new(),
        })
        .collect();
    for (n, lead) in numbers.iter().enumerate() {
        assert!(
            lead.contains(&format!("(part {})", n + 1)),
            "parts are numbered in order: {numbers:#?}"
        );
    }
}

/// The chunk request is the session's own prompt with the instruction in the tail, so the door's
/// cache holds every byte up to it; and on a door we host it says it is background work.
#[test]
fn the_chunk_request_shares_the_live_prompt_byte_for_byte() {
    let dir = Scratch::new("rc-l1-align");
    let (mut h, _asked) = session(&dir, "s-rc-align", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    let job = h.rolling_next_job(false).expect("a chunk is eligible");
    assert_eq!(
        job.items,
        h.items(),
        "the conversation is sent as it stands"
    );
    assert_eq!(job.system, h.provider_system());
    let door = hosted_door();
    let tail = crate::harness::rolling::request_tail(&job);
    let live = letibot_backend::TurnRequest {
        system: &job.system,
        tools_json: &job.tools_json,
        items: &job.items,
        tail: &[],
        max_output_tokens: None,
        thinking: None,
        json: false,
    };
    let piece = letibot_backend::TurnRequest {
        tail: &tail,
        max_output_tokens: Some(job.cap),
        thinking: job.thinking,
        ..live
    };
    let a = door.body(&live).expect("the live body builds");
    let b = door.body(&piece).expect("the piece's body builds");
    let (ma, mb) = (
        a["messages"].as_array().unwrap(),
        b["messages"].as_array().unwrap(),
    );
    assert_eq!(mb.len(), ma.len() + 1, "one message more: the instruction");
    assert_eq!(
        &mb[..ma.len()],
        &ma[..],
        "every live message is byte-identical"
    );
    assert_eq!(b["priority"], "background", "Mia reads the body field");
}

fn hosted_door() -> letibot_provider::OpenAiProvider {
    let name = format!("rc-l1-stub-{}", std::process::id());
    let file = std::env::temp_dir()
        .join(format!("letibot-{name}"))
        .join("providers.toml");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\n\
             url = \"http://127.0.0.1:1/v1/chat/completions\"\nmodel = \"m\"\n\
             window = 262144\nhosting = \"self\"\n"
        ),
    )
    .unwrap();
    let preset = letibot_provider::registry::lookup(&name, Some(&file)).expect("the entry reads");
    let creds = letibot_provider::Credentials {
        key: String::new(),
        from: "test".into(),
        prices: Default::default(),
        url: Some("http://127.0.0.1:1/v1/chat/completions".into()),
    };
    letibot_provider::OpenAiProvider::new(preset, Some("m"), creds).with_self_hosted(true)
}

/// A piece runs only in a pause, and a turn that starts stops it: nothing is stored, and the stop
/// is counted against the chunk.
#[test]
fn a_turn_stops_a_piece_in_flight() {
    let dir = Scratch::new("rc-l1-stop");
    let (mut h, asked) = session(&dir, "s-rc-stop", true);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    // Past the soft line: half of a window this size is behind the session.
    h.cfg.context_window = Some(120_000);
    h.rolling_idle_for(Duration::from_secs(5));
    assert!(!h.rolling_due(), "five seconds is not a pause");
    h.rolling_idle_for(Duration::from_secs(30));
    assert!(h.rolling_due(), "a pause starts a piece");
    assert!(h.rolling_running());
    let from = h
        .rolling_next_job(false)
        .expect("the chunk is still unwritten")
        .chunk
        .from;
    let waited = std::time::Instant::now();
    while asked.chunk_requests.load(Ordering::SeqCst) == 0 && waited.elapsed().as_secs() < 5 {
        std::thread::sleep(Duration::from_millis(5));
    }
    talk(&mut h, 24, 1);
    assert!(!h.rolling_running(), "the turn stopped the piece");
    assert_eq!(h.rolling_preempted(from), 1);
    let stored = h
        .store()
        .expect("a store")
        .fold_chunks(h.transcript_id())
        .expect("the rows read");
    assert!(stored.is_empty(), "a stopped piece stores nothing");
}

/// A session past its soft line on a door the box's `leticode.toml` names. The door name is the
/// test's: pieces and their measured rates are kept per door for the whole process.
fn on_a_named_door(dir: &Scratch, id: &str, slow: bool) -> (Harness, Arc<Asked>, OwnBox) {
    on_a_door(
        dir,
        id,
        slow,
        "http://127.0.0.1:1/v1/chat/completions",
        "",
        24,
    )
}

/// The same after `turns` operator turns, on the server at `url`, with `keys` added to the door.
fn on_a_door(
    dir: &Scratch,
    id: &str,
    slow: bool,
    url: &str,
    keys: &str,
    turns: usize,
) -> (Harness, Arc<Asked>, OwnBox) {
    let own = OwnBox::new(
        id,
        &format!(
            "[provider.{id}]\nprotocol = \"chat-completions\"\n\
             url = \"{url}\"\nmodel = \"m\"\n\
             hosting = \"self\"\nwindow = 120000\n{keys}"
        ),
    );
    let config = own.providers().parent().expect("the config dir");
    std::fs::write(
        config.join("leticode.toml"),
        format!("[rolling_compaction]\ndoors = [\"{id}\"]\n"),
    )
    .expect("leticode.toml");
    let (mut h, asked) = session(dir, id, slow);
    // The file is newer than the session, as an edit under a running daemon is.
    h.leticode_seen = Default::default();
    talk(&mut h, 0, turns);
    h.cfg.providers_file = Some(own.providers().to_path_buf());
    h.cfg.context_window = Some(120_000);
    h.cfg.provider = Some(crate::config::ProviderConfig {
        name: id.into(),
        model: Some("m".into()),
        ..Default::default()
    });
    assert!(
        h.rolling_compaction_now(),
        "the file names this session's door"
    );
    (h, asked, own)
}

/// A wake with nothing to say, by the door the daemon takes it through.
fn empty_wake(h: &mut Harness) {
    let ran = crate::turn_tail::run_turn(
        h,
        &mut crate::turn_tail::Bare,
        crate::turn_tail::Door::Wake,
        |h| h.wake(),
    );
    assert!(ran.is_none(), "nothing was waiting, so no turn ran");
}

/// A seat in a room is woken every few seconds with nothing to say. None of those is a turn, so
/// the pause goes on ageing and the configured door gets its record.
#[test]
fn an_empty_wake_does_not_restart_the_pause() {
    let dir = Scratch::new("rc-empty-wake");
    let (mut h, asked, _own) = on_a_named_door(&dir, "rc-empty-wake", false);
    h.rolling_idle_for(Duration::from_secs(30));
    empty_wake(&mut h);
    assert!(h.rolling_due(), "the pause is still thirty seconds old");
    letibot_provider::testing::wait_until("the piece is taken in", || {
        h.rolling_collect();
        !h.rolling_running()
    });
    assert_eq!(asked.chunk_requests.load(Ordering::SeqCst), 1);
    let stored = h
        .store()
        .expect("a store")
        .fold_chunks(h.transcript_id())
        .expect("the rows read");
    assert_eq!(stored.len(), 1, "one rolling record is stored");
}

/// Nor does it stop a piece in flight.
#[test]
fn an_empty_wake_does_not_stop_a_piece_in_flight() {
    let dir = Scratch::new("rc-wake-piece");
    let (mut h, _asked, _own) = on_a_named_door(&dir, "rc-wake-piece", true);
    h.rolling_idle_for(Duration::from_secs(30));
    assert!(h.rolling_due(), "a pause starts a piece");
    empty_wake(&mut h);
    assert!(h.rolling_running(), "no turn ran, so nothing stopped it");
}

/// A session with many one-minute pauses and a few of twenty minutes: a pause that has outlived
/// the short ones is one of the long ones, and the piece goes then.
#[test]
fn a_pause_that_outlived_the_short_ones_is_judged_by_the_long_ones() {
    let dir = Scratch::new("rc-long-pause");
    let (mut h, _asked, _own) = on_a_named_door(&dir, "rc-long-pause", false);
    h.rolling_paused_for(&[43, 60, 1214, 60, 1284, 60, 31, 60, 3088, 60, 74, 60]);
    h.rolling_idle_for(Duration::from_secs(30));
    assert!(!h.rolling_due(), "most pauses this old end within a minute");
    h.rolling_idle_for(Duration::from_secs(100));
    assert!(
        h.rolling_due(),
        "every pause this old lasted twenty minutes"
    );
}

/// A session with no other clock is still looked at when its pause is long enough, and one with
/// nothing to summarise asks for no look.
#[test]
fn a_pause_wakes_the_worker_by_itself() {
    let dir = Scratch::new("rc-clock");
    let (mut h, _asked, _own) = on_a_named_door(&dir, "rc-clock", false);
    h.turn_taken();
    h.begin_turn_clock(0);
    h.end_turn_clock();
    let at = h.rolling_next_at().expect("the turn's end asks for a look");
    let left = at.saturating_duration_since(std::time::Instant::now());
    assert!(left <= crate::harness::rolling::PAUSE, "{left:?}");
    h.rolling_idle_for(Duration::from_secs(30));
    h.cfg.context_window = Some(10_000_000);
    assert!(!h.rolling_due(), "below the soft line");
    assert!(h.rolling_next_at().is_none(), "nothing to look for");
}

// Beside a running turn: a turn that never pauses, on a door with a seat to spare.

use super::seat_limit::{Slots, slot_list, slots_server};

/// The session's own door in one long turn: `left` rounds each read the next file, then `done`.
struct LongTurn {
    door: Door,
    left: AtomicUsize,
}

impl letibot_backend::MessagesBackend for LongTurn {
    fn caps(&self) -> letibot_backend::BackendCaps {
        self.door.caps()
    }
    fn name(&self) -> &str {
        self.door.name()
    }
    fn model(&self) -> &str {
        self.door.model()
    }
    fn authority(&self) -> String {
        self.door.authority()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let live = self.door.asked.live_rounds.load(Ordering::SeqCst);
        let mut c = self.door.complete(req, on_delta)?;
        let left = self.left.load(Ordering::SeqCst);
        if self.door.asked.live_rounds.load(Ordering::SeqCst) == live || left == 0 {
            return Ok(c);
        }
        self.left.store(left - 1, Ordering::SeqCst);
        // A round takes long enough for a piece beside it to answer.
        std::thread::sleep(Duration::from_millis(20));
        c.text = "reading on".into();
        c.finish = letibot_backend::Finish::ToolCalls;
        c.tool_calls = vec![letibot_transcript::ToolCall {
            id: format!("c{left}"),
            name: "read".into(),
            arguments: format!("{{\"path\":\"part_{left}.txt\"}}"),
        }];
        Ok(c)
    }
}

/// One operator turn of `rounds` reads, each of a file of its own of about 8 KB.
fn a_long_turn(h: &mut Harness, dir: &Scratch, asked: &Arc<Asked>, rounds: usize) {
    for i in 1..=rounds {
        let body = format!("line of part {i}: the quick brown fox jumps over it\n").repeat(160);
        std::fs::write(dir.0.join(format!("part_{i}.txt")), body).expect("the file");
    }
    h.provider = Some(Box::new(LongTurn {
        door: Door {
            asked: asked.clone(),
            slow: false,
            thin: false,
        },
        left: AtomicUsize::new(rounds),
    }));
    h.submit_as_a_normal_session(Speaker::Operator, "read every part and say what is in them")
        .expect("the turn runs");
    let reads = h
        .items()
        .iter()
        .filter(
            |i| matches!(i, TranscriptItem::ToolResult { payload, .. } if payload.len() > 4_000),
        )
        .count();
    assert_eq!(reads, rounds, "every read answered with its file");
}

fn records(h: &Harness) -> Vec<letibot_tokencore::store::FoldChunk> {
    h.store()
        .expect("a store")
        .fold_chunks(h.transcript_id())
        .expect("the rows read")
}

/// The red-first case: one turn that passes the soft line and never pauses leaves chunk records,
/// and the wall's fold is composed from them.
#[test]
fn a_long_turn_writes_records_beside_itself_and_the_wall_uses_them() {
    let dir = Scratch::new("rc-beside");
    let (url, _) = slots_server(200, &slot_list(4, 1));
    let (mut h, asked, _own) = on_a_door(&dir, "rc-beside", false, &url, "max_concurrent = 4\n", 0);
    a_long_turn(&mut h, &dir, &asked, 45);
    let written = records(&h);
    assert!(written.len() >= 2, "records without a pause: {written:#?}");
    assert!(written.iter().all(|r| r.state == "written"), "{written:#?}");
    assert_eq!(asked.summary_turns.load(Ordering::SeqCst), 0);

    h.compact().expect("the wall folds");
    assert_eq!(
        asked.summary_turns.load(Ordering::SeqCst),
        0,
        "the fold is composed from the records"
    );
    assert!(letibot_turn::chunks::head(h.items()).segments >= written.len());
}

/// The last free seat is the turn's: a piece that would take it is not sent.
#[test]
fn a_piece_never_takes_the_doors_last_seat() {
    let dir = Scratch::new("rc-last-seat");
    let (url, _) = slots_server(200, &slot_list(4, 3));
    let (mut h, asked, _own) =
        on_a_door(&dir, "rc-last-seat", false, &url, "max_concurrent = 4\n", 0);
    a_long_turn(&mut h, &dir, &asked, 45);
    assert_eq!(asked.chunk_requests.load(Ordering::SeqCst), 0);
    assert!(records(&h).is_empty());
}

/// A door that states no `max_concurrent`, or whose `priority` pins the piece to the interactive
/// queue, has no seat known to be spare.
#[test]
fn a_door_with_no_batch_lane_gets_nothing_beside_a_turn() {
    for (id, keys) in [
        ("rc-no-limit", ""),
        (
            "rc-pinned",
            "max_concurrent = 4\npriority = \"interactive\"\n",
        ),
    ] {
        let dir = Scratch::new(id);
        let (url, _) = slots_server(200, &slot_list(4, 0));
        let (mut h, asked, _own) = on_a_door(&dir, id, false, &url, keys, 0);
        a_long_turn(&mut h, &dir, &asked, 45);
        assert_eq!(asked.chunk_requests.load(Ordering::SeqCst), 0, "{id}");
    }
}

/// A piece started in a pause goes on beside the next turn while the door has room, and is stopped
/// when the turn finds every seat taken, without the turn waiting for one.
#[test]
fn a_piece_goes_on_beside_a_turn_until_the_turn_needs_its_seat() {
    let dir = Scratch::new("rc-yield");
    let (url, said) = slots_server(200, &slot_list(4, 1));
    let (mut h, _asked, _own) = on_a_door(&dir, "rc-yield", true, &url, "max_concurrent = 4\n", 24);
    h.rolling_idle_for(Duration::from_secs(30));
    assert!(h.rolling_due(), "a pause starts a piece");
    let from = h
        .rolling_next_job(false)
        .expect("still unwritten")
        .chunk
        .from;
    talk(&mut h, 24, 1);
    assert!(h.rolling_running(), "the door has a seat for both");
    *said.lock().unwrap() = Slots {
        status: 200,
        body: slot_list(4, 4),
        metrics: None,
    };
    // Past the reading's fresh window.
    std::thread::sleep(Duration::from_millis(2200));
    let asked_at = std::time::Instant::now();
    h.wait_for_a_seat().expect("the round goes");
    assert!(asked_at.elapsed() < Duration::from_secs(2), "no wait");
    assert!(!h.rolling_running(), "the turn took the seat back");
    assert_eq!(h.rolling_preempted(from), 1);
}

/// What the server parks for a live request: a piece's request says `batch` in its header.
#[test]
fn a_piece_says_batch_in_its_header() {
    let dir = Scratch::new("rc-batch");
    let door = delta_door::start();
    let (mut h, _asked, _own) = on_a_door(
        &dir,
        "rc-batch",
        false,
        &door.url,
        "max_concurrent = 4\nkey = \"k\"\n",
        24,
    );
    h.rolling.door = None;
    h.rolling_catch_up();
    let posted = door.posted();
    assert!(!posted.is_empty(), "the piece reached the door");
    assert!(
        posted
            .iter()
            .all(|p| p.priority.as_deref() == Some("batch")),
        "{posted:#?}"
    );
}

/// A gap that survives the re-ask is patched in by the harness: the names later turns used are
/// appended to the stored record, and the row says `patched`.
#[test]
fn a_gap_left_after_the_reask_is_patched_into_the_record() {
    let dir = Scratch::new("rc-l1-patch");
    let (mut h, asked) = session(&dir, "s-rc-patch", false);
    let thin = || {
        Box::new(Door {
            asked: asked.clone(),
            slow: false,
            thin: true,
        })
    };
    h.provider = Some(thin());
    h.rolling_set_door(Arc::new(*thin()));
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    let (caught, got) = letibot_metrics::capture(|| h.rolling_catch_up());
    assert!(caught.written >= 1, "{caught:?}");
    let rows = h
        .store()
        .expect("a store")
        .fold_chunks(h.transcript_id())
        .expect("the rows read");
    let first = &rows[0];
    assert_eq!(first.state, "written");
    assert!(
        first.rendered.contains("/src/part_0.rs"),
        "the name later turns used is in the record: {}",
        first.rendered
    );
    let patched: Vec<_> = got
        .iter()
        .filter(|e| {
            e.kind == letibot_metrics::kind::CHUNK_SUMMARY
                && e.outcome.as_deref() == Some("patched")
        })
        .collect();
    assert!(!patched.is_empty(), "{got:#?}");
    assert!(
        patched[0]
            .get("patched")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            >= 1
    );
}

// The shadow lineage, against a loopback door that keeps the delta-turn contract.

use letibot_provider::delta_turns::{Chain, DeltaTurns};
use letibot_provider::testing::delta_door::{self, DeltaDoor};

static SHADOW_PRESET: letibot_provider::Preset = letibot_provider::Preset {
    name: "rolling-shadow-test",
    url: "http://127.0.0.1:9/v1/chat/completions",
    protocol: letibot_provider::Protocol::ChatCompletions,
    ..letibot_provider::presets::OPENAI
};

/// A door on `door` that continues the chain at `chain`: the session's own when `resend`, the
/// shadow's when not.
fn delta_provider(
    door: &DeltaDoor,
    chain: PathBuf,
    resend: bool,
    sink: Option<letibot_provider::delta_turns::Sink>,
) -> letibot_provider::OpenAiProvider {
    let creds = letibot_provider::Credentials {
        key: String::new(),
        from: "test".into(),
        prices: Default::default(),
        url: Some(door.url.clone()),
    };
    letibot_provider::OpenAiProvider::new(&SHADOW_PRESET, Some("darwin"), creds)
        .with_catalogue(Arc::new(letibot_provider::catalogue::Catalogue::default()))
        .with_self_hosted(true)
        .with_mid_system(Some(letibot_provider::MidSystem::AsUser))
        .with_session("s-shadow")
        .with_delta_turns(Some(DeltaTurns {
            chain: Chain::at(chain),
            sink,
            resend_on_miss: resend,
        }))
}

/// A session past its soft line with chunk records written, whose shadow goes to `door`.
fn shadowed(dir: &Scratch, id: &str, door: &DeltaDoor) -> Harness {
    let (mut h, _asked) = session(dir, id, false);
    h.cfg.context_window = Some(60_000);
    h.rolling_force(true);
    talk(&mut h, 0, 12);
    assert!(h.rolling_catch_up().written >= 1);
    let shadow = delta_provider(door, h.shadow_chain_path(), false, Some(h.shadow_sink()));
    h.shadow_set_door(
        Arc::new(shadow),
        crate::harness::rolling::shadow::Mode::Delta,
    );
    h
}

/// One pause: the shadow catches up with the written records.
fn pause(h: &mut Harness) {
    // A stopped extension frees the door when its request returns, so the pause may wait for it.
    letibot_provider::testing::wait_until("the pause extends the shadow", || {
        h.rolling_idle_for(Duration::from_secs(30));
        h.rolling_due()
    });
    h.shadow_wait();
}

fn messages(p: &delta_door::Posted) -> Vec<serde_json::Value> {
    p.body["messages"].as_array().cloned().unwrap_or_default()
}

fn segment_message(m: &serde_json::Value) -> bool {
    m["content"]
        .as_str()
        .is_some_and(|c| c.starts_with(letibot_turn::chunks::SEGMENT_LEAD))
}

/// Each pause after a record sends that record alone on the shadow's id: prefill only, no
/// generation prompt, at batch priority.
#[test]
fn the_shadow_is_extended_by_each_record() {
    let dir = Scratch::new("rc-shadow-extend");
    let door = delta_door::start();
    let mut h = shadowed(&dir, "s-shadow-extend", &door);
    let first_records = h.shadow_items().len();
    pause(&mut h);
    talk(&mut h, 12, 6);
    let caught = h.rolling_catch_up();
    assert!(caught.written > first_records, "{caught:?}");
    pause(&mut h);
    let posted = door.posted();
    assert_eq!(posted.len(), 2, "{posted:#?}");
    assert_eq!(posted[0].previous, None, "the first goes full");
    assert_eq!(
        messages(&posted[0])
            .iter()
            .filter(|m| segment_message(m))
            .count(),
        first_records
    );
    for p in &posted {
        assert_eq!(p.body["max_tokens"], 0, "prefill only");
        assert_eq!(p.body["add_generation_prompt"], false);
        assert_eq!(p.priority.as_deref(), Some("batch"));
    }
    assert_eq!(posted[1].previous.as_deref(), Some(posted[0].id.as_str()));
    let second = messages(&posted[1]);
    assert_eq!(second.len(), h.shadow_items().len() - first_records);
    assert!(second.iter().all(segment_message), "{second:#?}");
}

/// A live turn stops an extension in flight; the stopped request got no id, so the next pause
/// continues from the last complete one.
#[test]
fn a_live_turn_cancels_a_shadow_extension() {
    let dir = Scratch::new("rc-shadow-cancel");
    let door = delta_door::start();
    let mut h = shadowed(&dir, "s-shadow-cancel", &door);
    pause(&mut h);
    let complete = door.posted()[0].id.clone();
    talk(&mut h, 12, 6);
    assert!(h.rolling_catch_up().written > 0);
    door.stall_next();
    letibot_provider::testing::wait_until("the pause starts an extension", || {
        h.rolling_idle_for(Duration::from_secs(30));
        h.rolling_due()
    });
    letibot_provider::testing::wait_until("the held extension", || door.posted().len() == 2);
    talk(&mut h, 18, 1);
    assert!(!h.shadow_running_now(), "the turn stopped it");
    assert!(h.shadow_behind(), "a stopped extension covers nothing");
    pause(&mut h);
    let posted = door.posted();
    let last = posted.last().expect("the next extension");
    assert_eq!(
        last.previous.as_deref(),
        Some(complete.as_str()),
        "continued from the last complete id: {posted:#?}"
    );
}

/// The swap sends nothing itself: the live chain takes the shadow's link, and the next turn is a
/// delta on the shadow's id carrying only what the shadow does not hold and its own message.
#[test]
fn the_swap_sends_the_tail_on_the_shadow_and_switches_the_live_chain() {
    let dir = Scratch::new("rc-shadow-swap");
    let door = delta_door::start();
    let mut h = shadowed(&dir, "s-shadow-swap", &door);
    // Enough history that the composed base frees a fifth of the request.
    talk(&mut h, 12, 6);
    assert!(h.rolling_catch_up().written > 0);
    pause(&mut h);
    let shadow_id = door.posted()[0].id.clone();
    let live_chain = crate::harness::open::delta_chain_path(&h.cfg);
    h.provider = Some(Box::new(delta_provider(
        &door,
        live_chain.clone(),
        true,
        None,
    )));
    h.compact().expect("the swap lands");
    assert_eq!(door.posted().len(), 1, "the swap sends nothing by itself");
    let swapped = h.items().to_vec();
    let head = letibot_turn::chunks::head(&swapped);
    let link = Chain::at(live_chain).load().expect("the live chain");
    assert_eq!(
        link.response_id, shadow_id,
        "the live chain is the shadow's"
    );
    let ((), got) = letibot_metrics::capture(|| {
        talk(&mut h, 18, 1);
        h.rolling_watch_tick(true);
    });
    let next = door.posted().last().cloned().expect("the next turn");
    assert_eq!(next.previous.as_deref(), Some(shadow_id.as_str()));
    assert_eq!(
        messages(&next).len(),
        swapped.len() - head.segments + 1,
        "the facts item, the raw tail and the new message"
    );
    let row = got
        .iter()
        .find(|e| e.kind == letibot_metrics::kind::SWAP)
        .expect("the swap row");
    assert_eq!(row.get("shadow"), Some(&"delta".into()));
    assert!(row.get("tail_tokens").is_some(), "{row:?}");
    assert!(row.get("shadow_lag_tokens").is_some(), "{row:?}");
    assert!(row.get("swap_ttft_ms").is_some(), "{row:?}");
}

/// A 409 on an extension drops the shadow without a resend, and the swap falls back: the live
/// chain is empty, so the next turn goes full.
#[test]
fn a_miss_on_the_shadow_drops_it_and_the_swap_falls_back() {
    let dir = Scratch::new("rc-shadow-miss");
    let door = delta_door::start();
    let mut h = shadowed(&dir, "s-shadow-miss", &door);
    pause(&mut h);
    door.restart();
    talk(&mut h, 12, 6);
    assert!(h.rolling_catch_up().written > 0);
    let before = door.posted().len();
    pause(&mut h);
    assert_eq!(door.posted().len(), before + 1, "one miss, no resend");
    assert!(!h.shadow_chain_path().exists(), "the shadow is dropped");
    let live_chain = crate::harness::open::delta_chain_path(&h.cfg);
    h.provider = Some(Box::new(delta_provider(
        &door,
        live_chain.clone(),
        true,
        None,
    )));
    let ((), got) = letibot_metrics::capture(|| {
        h.compact().expect("the swap lands anyway");
        h.rolling_watch_tick(true);
    });
    assert!(Chain::at(live_chain).load().is_none(), "no live chain");
    let row = got
        .iter()
        .find(|e| e.kind == letibot_metrics::kind::SWAP)
        .expect("the swap row");
    assert_eq!(row.get("shadow"), Some(&"dropped".into()));
    talk(&mut h, 18, 1);
    assert_eq!(
        door.posted().last().unwrap().previous,
        None,
        "the next turn goes full"
    );
}

// The switch: `[rolling_compaction]` in the user's leticode.toml, per door, with the daemon's
// `LETIBOT_ROLLING_COMPACTION` over it.

fn table(text: &str) -> crate::leticode_config::RollingKeys {
    let dir = Scratch::new("rc-switch");
    let path = dir.0.join("leticode.toml");
    std::fs::write(&path, text).unwrap();
    crate::leticode_config::LeticodeConfig::load_as(&path, crate::leticode_config::Level::User)
        .expect("the table parses")
        .rolling_compaction
}

#[test]
fn rolling_compaction_is_off_unless_something_says_on() {
    use crate::harness::rolling::decide;
    let none = table("");
    assert!(!decide(None, None, &none, Some("darwin")));
    assert!(!decide(None, None, &none, None), "no door, nothing on");
}

#[test]
fn the_table_turns_it_on_for_the_doors_it_names_only() {
    use crate::harness::rolling::decide;
    let t = table("[rolling_compaction]\ndoors = [\"darwin\"]\n");
    assert!(decide(None, None, &t, Some("darwin")));
    assert!(
        decide(None, None, &t, Some("Darwin")),
        "a door name in any case"
    );
    assert!(!decide(None, None, &t, Some("deepseek41")));
    let all = table("[rolling_compaction]\ndefault = true\n");
    assert!(decide(None, None, &all, Some("deepseek41")));
}

#[test]
fn the_daemons_environment_wins_over_the_table() {
    use crate::harness::rolling::decide;
    let on = table("[rolling_compaction]\ndoors = [\"darwin\"]\n");
    let off = table("");
    assert!(
        !decide(None, Some("0"), &on, Some("darwin")),
        "0 forces off"
    );
    assert!(
        decide(None, Some("1"), &off, Some("deepseek41")),
        "1 forces on"
    );
    assert!(
        decide(None, Some("maybe"), &on, Some("darwin")),
        "anything else is the table's"
    );
    assert!(
        !decide(Some(false), Some("1"), &on, Some("darwin")),
        "a test's own switch is last"
    );
}

#[test]
fn the_table_is_the_users_and_refuses_what_it_does_not_know() {
    let dir = Scratch::new("rc-switch-refuse");
    let path = dir.0.join("leticode.toml");
    std::fs::write(&path, "[rolling_compaction]\ndoors = [\"darwin\"]\n").unwrap();
    let project = crate::leticode_config::LeticodeConfig::load_as(
        &path,
        crate::leticode_config::Level::Project,
    );
    assert!(
        project.is_err(),
        "a project file does not decide this box's doors"
    );
    std::fs::write(&path, "[rolling_compaction]\ndors = [\"darwin\"]\n").unwrap();
    let typo =
        crate::leticode_config::LeticodeConfig::load_as(&path, crate::leticode_config::Level::User);
    assert!(typo.unwrap_err().contains("`dors` is not a key"));
}
