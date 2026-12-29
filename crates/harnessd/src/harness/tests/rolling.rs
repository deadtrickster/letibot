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
    /// A name of its own, per test. One piece per door is the product's rule and `busy_doors` is a
    /// process global keyed by this name, so a name two tests share makes one of them wait for the
    /// other's piece: the pause under test answers false, and the test dies saying a pause started
    /// no piece. Doors are named after the session they belong to.
    name: String,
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
        &self.name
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
    // The door this session's pieces go to, named for the session. A piece is counted against the
    // model name: `busy_doors` (one piece per door) and `door_rates` are process globals keyed by
    // it, and a session with no provider of its own is named `local` - so every rolling test in
    // this binary is one door, and the piece one test holds answers another's pause no. Measured:
    // 7 of 20 runs of this module at 24 threads died on "a pause starts a piece".
    //
    // The name has to be a door the session can read, so the test's scratch dir carries its own
    // `providers.toml`: the address in it is one no process may bind, because the rounds go to the
    // fake door above and never to the wire.
    let name = door_name(id);
    let providers = dir.0.join("providers.toml");
    std::fs::write(
        &providers,
        format!(
            "[provider.{name}]\nprotocol = \"chat-completions\"\nkey = \"sk-test\"\n\
             model = \"glm-5.3\"\nwindow = 200000\nhosting = \"self\"\n\
             url = \"http://127.0.0.1:1/v1/chat/completions\"\n"
        ),
    )
    .expect("the session names its own door");
    cfg.providers_file = Some(providers);
    cfg.provider = Some(crate::config::ProviderConfig {
        name: name.clone(),
        model: Some("glm-5.3".into()),
        api_key: Some("sk-test".into()),
        thinking: false,
    });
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
        name: name.clone(),
    }));
    h.rolling_set_door(Arc::new(Door {
        asked: asked.clone(),
        slow,
        thin: false,
        name,
    }));
    (h, asked)
}

/// The name one test's door answers to. It carries the session id so that no two tests in this
/// binary share a door: see [`Door::name`] and the name on the session's provider, which is what
/// `busy_doors` actually counts.
fn door_name(id: &str) -> String {
    format!("glm-{id}")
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

/// The chunk writer and the fold it feeds leave the session at the point the person put it at.
#[test]
fn rolling_chunks_and_their_fold_keep_the_mode() {
    use letibot_tools::mode::Mode;
    for (asked, stands) in [
        (Mode::ALLOW_ALL, Mode::ALLOW_ALL_HERE),
        (Mode::READ_ONLY, Mode::READ_ONLY),
    ] {
        let dir = Scratch::new("rc-l1-mode");
        let (mut h, _asked) = session(&dir, "s-rc-mode", false);
        h.move_mode(asked, asked == Mode::ALLOW_ALL)
            .expect("the point moves");
        h.rolling_force(true);
        talk(&mut h, 0, 24);
        assert!(h.rolling_catch_up().written >= 2);
        assert_eq!(h.config().mode, stands, "after the chunks");
        h.compact().expect("the wall folds");
        assert_eq!(h.config().mode, stands, "after the fold");
        assert_eq!(h.live_point(), stands, "and what a child is handed");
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
        max_output_tokens: None,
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
    // A name of its own for every call. Named by pid alone, every test in this binary shared one
    // entry, and the file it is read from was rewritten under whichever test got there second.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let name = format!(
        "rc-l1-stub-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    );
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
    // The turn is meant to catch a piece that is really at its door, so this is the premise of
    // the test and not a grace: a piece that never reached the door is a failure, said as one.
    letibot_provider::testing::wait_until("the piece reached its door", || {
        asked.chunk_requests.load(Ordering::SeqCst) > 0
    });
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

/// A wake through the turn tail that finds nothing to say, as a ring with no news behind it does.
fn empty_wake(h: &mut Harness) {
    let out = crate::turn_tail::run_turn(
        h,
        &mut crate::turn_tail::Bare,
        crate::turn_tail::Door::Wake,
        |h| h.wake(),
    );
    assert!(out.is_none(), "the wake had nothing to say");
}

/// A wake with nothing to say is not a turn: a session rung every few seconds still reaches its
/// pause, and a piece in flight runs on.
#[test]
fn an_empty_wake_neither_ends_the_pause_nor_stops_a_piece() {
    let dir = Scratch::new("rc-l1-wake");
    let (mut h, _asked) = session(&dir, "s-rc-wake", true);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    h.cfg.context_window = Some(120_000);
    h.rolling_idle_for(Duration::from_secs(30));
    for _ in 0..3 {
        empty_wake(&mut h);
    }
    assert!(h.rolling_due(), "the pause outlived the empty wakes");
    let from = h
        .rolling_next_job(false)
        .expect("the chunk is still unwritten")
        .chunk
        .from;
    empty_wake(&mut h);
    assert!(h.rolling_running(), "an empty wake leaves the piece alone");
    assert_eq!(h.rolling_preempted(from), 0);
    talk(&mut h, 24, 1);
    assert!(!h.rolling_running(), "a prompt still stops it");
    assert_eq!(h.rolling_preempted(from), 1);
    assert!(!h.rolling_due(), "and a new pause starts from its end");
}

/// A fold takes the door from a piece in flight, whichever door asked for the fold.
#[test]
fn a_fold_stops_a_piece_in_flight() {
    let dir = Scratch::new("rc-l1-fold-stop");
    let (mut h, _asked) = session(&dir, "s-rc-fold-stop", true);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    h.cfg.context_window = Some(120_000);
    h.rolling_idle_for(Duration::from_secs(30));
    assert!(h.rolling_due(), "a pause starts a piece");
    h.compact().expect("the fold lands");
    assert!(!h.rolling_running(), "the fold stopped the piece");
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
            name: door_name("s-rc-patch"),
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

/// One of darwin's real answers, shortened, under a chunk record's headings: the whole record in
/// `reasoning_content`, no `</think>`, a stray wrapper's tail, and an empty `content`.
const DARWIN_CHUNK: &str = "\
## Decisions
- (1) NOT changed: `crates/room/tests/chat.rs::a_handle_in_two_projects_is_ambiguous_and_addressed_by_id` pins \"a name two seats carry addresses neither\".
- No `Hello.starter` (18 literals; roster is the verifiable source).

## Established
- `resolve_name` returns the ADDRESS (`cc@alpha` for a bridge, the session id for a session); `Message.to` prints the SHOWN handle (`alpha@lab2x1`).
- `letibot-room: passed 508 failed 0 45 targets, NEW failures: 0`

## Unresolved
- Open doubt: room count went 506 -> 508 (+2) while `package_dm` adds 7 tests; confirm the 7 ran (run the target alone).

## Failed

## Files
- `crates/room/src/tree.rs` - `Member` + new `starter` field.
- `crates/harnessd/src/room/link.rs:535` `its_own_project_only` - why a package has no host room.
</parameter>
</function>
</tool_call>";

/// A door that answers in the thought alone, as darwin does.
struct ThoughtDoor {
    thought: String,
    finish: letibot_backend::Finish,
}

impl letibot_backend::MessagesBackend for ThoughtDoor {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "darwin"
    }
    fn model(&self) -> &str {
        "darwin"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        Ok(letibot_backend::Completion {
            reasoning: self.thought.clone(),
            finish: self.finish.clone(),
            ..completion("", 1_000)
        })
    }
}

fn chunk_answer(h: &Harness, thought: &str, finish: letibot_backend::Finish) -> String {
    let job = h.rolling_next_job(true).expect("a chunk is due");
    let door = ThoughtDoor {
        thought: thought.into(),
        finish,
    };
    crate::harness::rolling::run_job(&job, &door, &std::sync::atomic::AtomicBool::new(false)).text
}

#[test]
fn a_chunk_record_written_in_the_thought_is_the_answer() {
    use letibot_backend::Finish;
    let dir = Scratch::new("rc-l1-thought");
    let (mut h, _asked) = session(&dir, "s-rc-thought", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    let record = DARWIN_CHUNK.split("\n</parameter>").next().unwrap();
    assert_eq!(chunk_answer(&h, DARWIN_CHUNK, Finish::Stop), record);
    assert_eq!(
        chunk_answer(&h, "I should list the decisions first.", Finish::Stop),
        "",
        "a thought with no record is still no answer"
    );
    assert_eq!(
        chunk_answer(&h, DARWIN_CHUNK, Finish::Length),
        "",
        "a thought the cap cut off may end inside its record"
    );
}

/// The gate reads the record taken from a thought as it reads any other, and the piece is stored.
#[test]
fn a_chunk_record_taken_from_the_thought_is_stored() {
    let dir = Scratch::new("rc-l1-thought-kept");
    let (mut h, _asked) = session(&dir, "s-rc-thought-kept", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    h.rolling_set_door(Arc::new(ThoughtDoor {
        thought: "## Decisions\n- keep going\n## Established\n## Unresolved\n## Failed\n## Files\n\
                  </parameter>\n</function>\n</tool_call>"
            .into(),
        finish: letibot_backend::Finish::Stop,
    }));
    let caught = h.rolling_catch_up();
    assert!(caught.written >= 1, "{caught:?}");
    assert_eq!(caught.refused, 0, "{caught:?}");
    let rows = h
        .store()
        .expect("a store")
        .fold_chunks(h.transcript_id())
        .expect("the rows read");
    assert!(
        rows[0].summary_text.ends_with("## Files"),
        "{}",
        rows[0].summary_text
    );
}

/// The end of a real chunk answer whose thinking left the record too little room: 3512 tokens were
/// allowed, the thought spent most of them and the record stopped here, in the middle of a line.
const DARWIN_CUT: &str = "\
## Decisions
- Reuse `starter_of_row` for the join instead of writing a second rule.

## Established
- No `Member { ... }` literal remains outside `crates/room/` and `crates/harnessd/` (workspace grep).

## Unresolved
- Whether `project_of(to)` is `Some(OTHER)` for the bridge starter in";

const DARWIN_REST: &str = " the test - open.\n\n## Failed\n\n## Files\n- `docs/room.md` - changed.";

/// A door whose answer needs 5000 tokens, thought and record together, and is cut under any cap
/// below that. `cut` cuts it whatever the request asked, as a full context does.
struct LongThinker {
    cut: bool,
}

impl letibot_backend::MessagesBackend for LongThinker {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "darwin"
    }
    fn model(&self) -> &str {
        "darwin"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let cut = self.cut || req.max_output_tokens.is_some_and(|n| n < 5_000);
        let mut c = completion(DARWIN_CUT, 1_000);
        c.reasoning = "Let me write concisely.".into();
        if cut {
            c.finish = letibot_backend::Finish::Length;
        } else {
            c.text.push_str(DARWIN_REST);
        }
        Ok(c)
    }
}

#[test]
fn a_chunk_record_is_not_cut_by_the_thinking_before_it() {
    let dir = Scratch::new("rc-l1-room");
    let (mut h, _asked) = session(&dir, "s-rc-room", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    let job = h.rolling_next_job(true).expect("a chunk is due");
    let never = std::sync::atomic::AtomicBool::new(false);
    let answer = crate::harness::rolling::run_job(&job, &LongThinker { cut: false }, &never);
    assert_eq!(answer.error, None);
    assert_eq!(answer.text, format!("{DARWIN_CUT}{DARWIN_REST}"));
}

/// An answer the door cut is no record: nothing is stored, and the piece is asked again later.
#[test]
fn a_chunk_record_the_door_cut_is_not_stored() {
    let dir = Scratch::new("rc-l1-cut");
    let (mut h, _asked) = session(&dir, "s-rc-cut", false);
    h.rolling_force(true);
    talk(&mut h, 0, 24);
    h.rolling_set_door(Arc::new(LongThinker { cut: true }));
    let caught = h.rolling_catch_up();
    assert_eq!(
        (caught.failed, caught.written, caught.refused),
        (1, 0, 0),
        "{caught:?}"
    );
}

/// Answers a chunk with a record over the bound, then with `second`.
struct FatDoor {
    second: String,
    asks: Arc<Mutex<Vec<String>>>,
}

fn fat_record() -> String {
    format!(
        "## Decisions\n{}## Established\n## Unresolved\n## Failed\n## Files",
        "- keep going with the same rule as before\n".repeat(2_000)
    )
}

impl letibot_backend::MessagesBackend for FatDoor {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "darwin"
    }
    fn model(&self) -> &str {
        "darwin"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        let last = req.tail.last().map(letibot_sessionlog::view::body_of);
        self.asks.lock().unwrap().push(last.unwrap_or_default());
        let text = if req.tail.len() == 1 {
            fat_record()
        } else {
            self.second.clone()
        };
        Ok(completion(&text, 1_000))
    }
}

/// The bound on a record's size is held on the record itself: one ask to shorten it, then refused.
#[test]
fn a_chunk_record_over_its_bound_is_asked_again_then_refused() {
    let short = "## Decisions\n- keep going\n## Established\n## Unresolved\n## Failed\n## Files";
    for (tag, second, state) in [
        ("short", short.to_string(), "written"),
        ("fat", fat_record(), "refused"),
    ] {
        let dir = Scratch::new(&format!("rc-l1-bound-{tag}"));
        let (mut h, _asked) = session(&dir, "s-rc-bound", false);
        h.rolling_force(true);
        talk(&mut h, 0, 24);
        let asks = Arc::new(Mutex::new(Vec::new()));
        h.rolling_set_door(Arc::new(FatDoor {
            second,
            asks: asks.clone(),
        }));
        h.rolling_catch_up();
        let rows = h
            .store()
            .expect("a store")
            .fold_chunks(h.transcript_id())
            .expect("the rows read");
        assert_eq!(rows[0].state, state, "{tag}");
        assert_eq!(rows[0].attempts, 2, "{tag}");
        let asks = asks.lock().unwrap();
        assert!(asks[1].contains("is too long"), "{tag}: {}", asks[1]);
    }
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
pub(super) fn delta_provider(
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
