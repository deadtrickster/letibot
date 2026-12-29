//! The wall as the provider speaks it: a context-length refusal is the wall, and every door
//! that starts a turn recovers from it. The wedge this file is the regression guard for

use letibot_harnessd::Sessions;
use letibot_harnessd::config::Config;
use letibot_harnessd::harness::{Harness, HarnessError};
use letibot_harnessd::{Dialect, Parts};
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{SessionRecord, Store, TodoBy, TodoCondition, TodoItem, TodoStatus};

/// The shared fixtures: the canned turn these tests replay, and the vocabulary a harness
/// opens with.
mod support;

use support::canned;
use support::canned::Reply;
use support::qwen::{a_plain_answer_turn, ids, spoken};

const WANTED: Dialect = Dialect::Qwen;

/// The measured deepseek body, verbatim - an OpenAI-shaped provider, plain text, the numbers in
/// the sentence and a request id trailing. A matcher that stopped at `Please reduce the length` would
/// be matching a sentence.
const OPENAI_REFUSAL: &str = "This model's maximum context length is 1048576 tokens. However, you requested 1463497 tokens (1463497 in the messages, 0 in the completion). Please reduce the length of the messages or completion. (request_id: 8a448ce7-fabf-4ffa-b350-16e6ddeed6ac)";

/// The measured llama.cpp body, verbatim - JSON with a type field, the
/// numbers as fields. This is the structured half of the matcher's diet.
const LLAMACPP_REFUSAL: &str = r#"{"error":{"code":400,"message":"request (1504198 tokens) exceeds the available context size (262144 tokens), try increasing it","type":"exceed_context_size_error","n_prompt_tokens":1504198,"n_ctx":262144}}"#;

/// A 400 that is NOT about context length - also measured, in the same log -
/// and the shape the matcher must refuse to read as the wall.
const INVALID_TOKENS: &str = r#"{"error":{"code":400,"message":"Prompt contains invalid tokens","type":"invalid_request_error"}}"#;

fn config(store: &std::path::Path, session_id: &str) -> Config {
    // The box's own providers.toml would move the session onto a live model.
    letibot_testenv::isolate();
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = WANTED;
    // No retry ladder: a refusal is deterministic in the bytes, and waiting 1+2+4+8+16+32 seconds to
    // be told so again is the suite's time, not the test's question.
    cfg.http_retries = 0;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

/// A directory that removes itself, because a test that leaks a store per run
/// eventually fills the disk and the run that finds out is not this one.
struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self { path }
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// Qwen's own ids, the same values the turn crate's canned tests pin.
const THINK_OPEN: u32 = 248068;
const THINK_CLOSE: u32 = 248069;
const TOOL_CALL_OPEN: u32 = 248058;
const TOOL_CALL_CLOSE: u32 = 248059;

/// The wedge's own first half: one round that answers the prompt with a BATCH of ten `read`
/// calls, which is the shape that pushes a session past its wall by ACCUMULATION.
fn a_turn_of_ten_reads(vocab: &letibot_tokencore::Vocab, rel: &str) -> Vec<canned::Frame> {
    let mut round0 = vec![canned::Frame::Progress {
        total: 30,
        processed: 30,
    }];
    round0.push(canned::Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    round0.push(canned::Frame::Token {
        id: THINK_CLOSE,
        text: "",
    });
    let mut control = 2u64;
    let mut spoken_ids = 0usize;
    for offset in (0..10).map(|n| 1 + n * 260) {
        let call = format!(
            "\n<function=read>\n<parameter=path>\n{rel}\n</parameter>\n<parameter=offset>\n{offset}\n</parameter>\n<parameter=limit>\n260\n</parameter>\n</function>\n"
        );
        let call_ids = ids(vocab, &call);
        spoken_ids += call_ids.len();
        control += 2;
        round0.push(canned::Frame::Token {
            id: TOOL_CALL_OPEN,
            text: "<tool_call>",
        });
        round0.extend(spoken(vocab, &call_ids));
        round0.push(canned::Frame::Token {
            id: TOOL_CALL_CLOSE,
            text: "</tool_call>",
        });
    }
    round0.push(canned::Frame::Final {
        stop_type: "eos",
        // The accumulator counts what was streamed; this must agree exactly or
        // the turn dies in `CountMismatch` before the wall is ever reached.
        n_decoded: (spoken_ids as u64) + control,
        n_prompt: 30,
        cache_n: 0,
    });
    round0
}

/// The file the ten reads read: 260 numbered lines, ~3950 tokens as `read` renders them
/// and [`ten_reads_of`] measures that rather than trusting this number.
fn write_the_big_file(dir: &TempDir, cfg: &mut Config) -> String {
    let big = dir.path().join("big.txt");
    let mut body = String::new();
    for i in 0..260 {
        body.push_str(&format!(
            "line {i}: the quick brown fox jumps over the lazy dog\n"
        ));
    }
    std::fs::write(&big, body).expect("the file to read is written");
    cfg.workspace = dir.path().to_path_buf();
    "big.txt".to_string()
}

/// The margin `plan_cut` adds beside `WRITE_ROOM`. It is private in `letibot_turn`, so it is
/// a number here - and the assertion in `a_refusal_on_a_stuck_session_still_folds` is what
/// fails, with the numbers, if it ever grows.
const CUT_MARGIN: u64 = 8_192;

/// The room a two-half fold needs beyond the prompt itself - `WRITE_ROOM` and `CUT_MARGIN`.
const CUT_ROOM: u64 = letibot_turn::compaction::WRITE_ROOM + CUT_MARGIN;

/// The room ONE rolling pass needs beyond the prompt: the record a pass carries in, the ask
/// after it, and the `max_tokens` its own record is written in - all four terms are sent in one
/// request, and a door refuses one whose prompt and cap together outgrow its window. Below this
/// `rolling_room` answers `None` and the daemon refuses the fold with its own sentence, so a window
/// sized from [`CUT_ROOM`] alone can no longer fold a long history at all.
fn a_pass() -> u64 {
    letibot_turn::compaction::CARRY_ROOM
        + letibot_turn::compaction::ASK_ROOM
        + u64::from(letibot_turn::compaction::rolling_output_tokens())
}

/// A window these fixtures fold in: the prompt, the room ONE rolling pass needs, and a slice of the
/// history itself - so the reads still overrun the window and the fold still has work to do.
fn a_window_over_the_reads(prompt: u64, history: u64) -> u64 {
    prompt + a_pass() + history / 2
}

/// The prompt this box composes for this seat, in tokens - measured, through the door the
/// daemon uses.
fn the_prompt_this_box_composes(tag: &str, parts: &Parts, cfg: &Config) -> u64 {
    let dir = TempDir::new(tag);
    let id = "the-prompt-this-box-composes";
    let mut probe = cfg.clone();
    probe.store = Some(dir.path().join("sessions.db"));
    probe.session_id = id.to_string();
    let registry = Registry::new();
    registry
        .create(id, "", Sessions::wiring(&probe))
        .expect("the probe is in the registry");
    let sessions = Sessions::open_first(parts, probe, registry).expect("the probe opens");
    sessions
        .harness_of(id)
        .expect("the probe is open")
        .prefix_tokens()
        .len() as u64
}

/// A window the TWO-HALF fold fits in, from the prompt that was measured - the room `plan_cut`
/// needs beyond it, and the reserve a turn needs ([`Config::headroom`], which is why the sum is not
/// the answer on its own). A manual `/compact` of a history that fits is what this sizes, and the
/// reported counts are its own - so it stays the number it always was.
fn a_window_the_fold_fits_in(cfg: &Config, prompt: u64) -> u64 {
    let mut sizing = cfg.clone();
    sizing.context_window = Some(prompt + CUT_ROOM);
    prompt + CUT_ROOM + sizing.headroom()
}

/// A window a ROLLING fold fits in: the prompt, the room one pass needs beyond it, and the
/// reserve a turn needs. A fixture that must fold a long history at a small window takes this one -
/// below `a_pass` over the prompt, `rolling_room` answers `None` and no fold of a long history can
/// be planned at all.
fn a_window_a_pass_fits_in(cfg: &Config, prompt: u64) -> u64 {
    let mut sizing = cfg.clone();
    sizing.context_window = Some(prompt + a_pass());
    prompt + a_pass() + sizing.headroom()
}

/// What the ten `read`s of [`write_the_big_file`]'s file append, in this vocabulary's tokens -
/// the file's own text, counted with the session's own counter. `read` numbers its lines as well, so
/// this under-counts, which is the side a wall wants to be on.
fn ten_reads_of(vocab: &letibot_tokencore::Vocab, dir: &TempDir, rel: &str) -> u64 {
    let body = std::fs::read_to_string(dir.path().join(rel)).expect("the file the reads read");
    ids(vocab, &body).len() as u64 * 10
}

/// The session row a resumed daemon needs, carrying the guard's stood-down pair - the state a
/// restart must keep. A `measured` over the window is not the provider's count and is refused
/// (`restore_auto_compact`).
fn seed_a_stood_down_session(path: &std::path::Path, session_id: &str, before: u64, measured: u64) {
    let s = Store::open(path).expect("seeding");
    s.put_session(&SessionRecord {
        id: session_id.into(),
        title: Some("the wedged session".into()),
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        // The scratch dir, where `write_the_big_file` puts the file a resumed
        // session reads: a resume seats the session at its ROW's root, not the config's.
        workspace_root: path
            .parent()
            .expect("the store is in a dir")
            .display()
            .to_string(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .expect("the session row");
    // The pair the controller wrote when its ladder ran out: what was folded, and the measured count
    // after it - inside this fixture's window, because a provider's count cannot exceed its window.
    s.set_auto_compact_stood_down(session_id, Some((before, measured)))
        .expect("the stood-down pair");
}

/// The warnings a session's log holds, code and detail, in order - the order
/// is half of every assertion below (announced before attempted before done).
fn warnings_of(hub: &Hub) -> Vec<(String, String)> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
            _ => None,
        })
        .collect()
}

fn at(warnings: &[(String, String)], code: &str, text: &str) -> usize {
    warnings
        .iter()
        .position(|(c, d)| c == code && d.contains(text))
        .unwrap_or_else(|| panic!("no {code} warning saying {text:?} — the log:\n{warnings:#?}"))
}

/// THE CHAIN, through the daemon's own door, with the guard already fired - and released by
/// the first measured count. The no-progress finding is restored from the store the way a
/// restarted daemon restores it, and `Stuck` is not for good
#[test]
fn a_stuck_session_is_released_by_a_measured_count_and_then_compacts_at_the_wall() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-refused-daemon");
    let path = dir.path().join("sessions.db");
    let session_id = "refused-daemon-test";

    let mut cfg = config(&path, session_id);
    let rel = write_the_big_file(&dir, &mut cfg);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;
    let prompt = the_prompt_this_box_composes("harnessd-refused-daemon-prompt", &parts, &cfg);
    let history = ten_reads_of(vocab, &dir, &rel);
    // The middle of the band: far enough above the fold's floor for a pass to be planned at all
    // (`a_pass`), far enough below the reads that they overrun it.
    let window = a_window_over_the_reads(prompt, history);
    let reserve = {
        let mut sizing = cfg.clone();
        sizing.context_window = Some(window);
        sizing.headroom()
    };

    // The guard's finding is on the row BEFORE the daemon opens, exactly as a
    // restart would find it - which also proves the restore (asserted below).
    seed_a_stood_down_session(&path, session_id, window + window / 4, window - reserve);
    cfg.context_window = Some(window);

    // Request one: the prompt turn, answered with the batch of reads. Request two: round one, REFUSED
    // in deepseek's own words, verbatim. Then the summary turn of each pass a local `Cut` fold runs,
    // the continuation's answer, and spares.
    let half = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked for a file; it was read ten times; the work continues",
        30,
    );
    let half2 = a_plain_answer_turn(
        vocab,
        "summarising",
        "the earlier history: the same file, read again; nothing else happened",
        30,
    );
    let continued = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let spare = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let spare2 = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let scripts = vec![
        Reply::Frames(a_turn_of_ten_reads(vocab, &rel)),
        Reply::Frames(half),
        Reply::Frames(half2),
        Reply::Frames(continued),
        Reply::Frames(spare),
        Reply::Frames(spare2),
    ];
    // More requests than a fold of this window spends: the script cycles, so a fifth pass costs
    // nothing to answer - but a request nobody accepts is the client waiting on a socket, which is
    // a hang rather than a failure.
    let serv = canned::Canned::serve_replies(scripts, 16);
    cfg.endpoint = serv.endpoint.clone();

    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let hub = registry.get(session_id).expect("the hub is the registry's");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");

    // The guard's finding came back with the session: the pre-emptive door is stood down, or none of
    // what follows means what it must. A refusal is folded from `Stuck` too, which is this test's
    // chain.
    assert!(
        sessions
            .harness_of(session_id)
            .is_some_and(|h| h.wall().is_stuck() && h.config().auto_compact),
        "the stood-down pair on the row restores as the controller's Stuck"
    );

    let out = sessions.submit_operator(session_id, "read big.txt and finish the task");
    assert!(
        out.is_ok(),
        "the prompt finishes on the summary, past the wall: {out:?}"
    );

    let warnings = warnings_of(&hub);

    // (1) The first round's measured count released the restored Stuck, and the
    // round loop's wall stop - stood down while stuck - stopped round one.
    let released = at(&warnings, "auto_compact", "re-armed: measured");
    let refused = at(&warnings, "context_wall", "stopping this turn");
    assert!(
        released < refused,
        "re-armed by a measurement, then the wall: {released} < {refused}"
    );

    // (2) The compaction that answered it was forced, announced as a `compacting` warning (state behind the progress line, not a row of its own) so an operator with automatic compaction off knows why it ran.
    let duress = at(&warnings, "compacting", "under duress");
    assert!(
        refused < duress,
        "the wall is announced before the compaction reacts to it"
    );

    // (3) It reached the overrun branch. The local `Cut` fold announces itself in its own words -
    // over the whole history, in passes - and the ordinary fold never runs on a session at its
    // wall, so the sentence is evidence of WHICH fold ran.
    let cut = at(&warnings, "compacting", "over the whole history");
    assert!(
        duress < cut,
        "the forced door announces before the fold it chose: {duress} < {cut}"
    );

    // (4) The fold landed: a `compacted` report, a forked transcript, and the
    // continuation AFTER the fork.
    let compacted = at(&warnings, "compacted", "tokens");
    assert!(
        cut < compacted,
        "the fold is chosen before it is reported: {cut} < {compacted}"
    );
    // The report is the one row the fold leaves: no `auto_compact` row names a size, and the
    // cut-off sentence travels on the report.
    assert!(
        !warnings
            .iter()
            .any(|(c, d)| c == "auto_compact" && d.contains('→')),
        "an `auto_compact` row repeats the report's numbers: {warnings:#?}"
    );
    assert_eq!(
        sessions
            .harness_of(session_id)
            .expect("the session is still open")
            .transcript_id(),
        format!("{session_id}#t1"),
        "the wedged session forked onto the compaction's base"
    );

    // (5) And the guard did not re-fire: this fold made room, which is the
    // difference between a session that recovers and one that is stood down
    // for good.
    assert!(
        !warnings
            .iter()
            .any(|(c, _)| c == "auto_compact_no_progress"),
        "a fold that made room does not trip the no-progress guard: {warnings:#?}"
    );
    // (6) And a fold that made room, measured (a local base is measured as it lands)
    // re-arms the stuck session: the finding is no longer for good.
    assert!(
        sessions
            .harness_of(session_id)
            .is_some_and(|h| !h.wall().is_stuck()),
        "a measured fold below the wall releases Stuck"
    );
}

/// A stored "measured" past the window is not a provider's count, and is not restored. Such a row
/// is cleared, and the session opens armed: the next measured round decides.
#[test]
fn a_stored_pair_past_the_window_is_not_restored_and_is_cleared() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-implausible-stuck");
    let path = dir.path().join("sessions.db");
    let session_id = "implausible-stuck";
    // A pair that IS the window's - the next lines overwrite it with the implausible one
    // which is this test's subject.
    seed_a_stood_down_session(&path, session_id, 1_000_000, 900_000);
    Store::open(&path)
        .unwrap()
        .set_auto_compact_stood_down(session_id, Some((3_213_409, 1_687_673)))
        .unwrap();
    let mut cfg = config(&path, session_id);
    cfg.context_window = Some(1_000_000);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let hub = Hub::new(session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    assert_eq!(
        h.restore_auto_compact(),
        None,
        "an implausible pair is not restored"
    );
    let row = Store::open(&path)
        .unwrap()
        .session(session_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        row.auto_compact_stood_down, None,
        "and it is cleared from the row"
    );
}

/// A refusal on a STUCK session is still folded - the wedge itself, against the controller
/// that replaced the latches.
#[test]
fn a_refusal_on_a_stuck_session_still_folds() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-refused-stuck");
    let path = dir.path().join("sessions.db");
    let session_id = "refused-stuck-test";

    let mut cfg = config(&path, session_id);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;

    // The window: this box's prompt, the room a two-half fold needs beyond it, and the
    // reserve a turn needs. Nothing here is a number that fits one home's instruction file.
    let prompt = the_prompt_this_box_composes("harnessd-refused-stuck-prompt", &parts, &cfg);
    let window = a_window_a_pass_fits_in(&cfg, prompt);
    let reserve = {
        let mut sizing = cfg.clone();
        sizing.context_window = Some(window);
        sizing.headroom()
    };

    // The finding a restart must keep, in this window's own numbers: a fold of
    // `before` measured `measured`, still at the wall.
    seed_a_stood_down_session(&path, session_id, window + window / 4, window - reserve);
    cfg.context_window = Some(window);

    let half = a_plain_answer_turn(vocab, "summarising", "the operator asked for a task", 30);
    let half2 = a_plain_answer_turn(vocab, "summarising", "nothing else happened", 30);
    let continued = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let spare = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let scripts = vec![
        Reply::Status {
            code: 400,
            body: OPENAI_REFUSAL.into(),
        },
        Reply::Frames(half),
        Reply::Frames(half2),
        Reply::Frames(continued),
        Reply::Frames(spare),
    ];
    // More requests than a fold of this window spends: the script cycles, so a fifth pass costs
    // nothing to answer - but a request nobody accepts is the client waiting on a socket, which is
    // a hang rather than a failure.
    let serv = canned::Canned::serve_replies(scripts, 16);
    cfg.endpoint = serv.endpoint.clone();

    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let hub = registry.get(session_id).expect("the hub is the registry's");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");
    {
        let h = sessions
            .harness_of(session_id)
            .expect("the session is open");
        // The room the fold needs, asserted rather than assumed - the window was built from a
        // probe open's prompt and this is the seated one; a prompt that outgrew the window would make
        // the fold `Hopeless`, and this line is where that is said with the numbers.
        let seated = h.prefix_tokens().len() as u64;
        assert!(
            seated + a_pass() < window,
            "a rolling fold needs {} tokens of room over the prompt (a carried record, the ask and \
             the cap its own record is written in): this session was seated with {seated}, and {} \
             of a {window}-token window is left",
            a_pass(),
            window - seated
        );
        assert!(h.wall().is_stuck(), "restored stuck");
    }

    let out = sessions.submit_operator(session_id, "finish the task");
    assert!(
        out.is_ok(),
        "a refusal on a stuck session is folded and the prompt finishes: {out:?}"
    );
    let warnings = warnings_of(&hub);
    let refused = at(&warnings, "context_wall", "the PROVIDER refused the prompt");
    let duress = at(&warnings, "compacting", "under duress");
    let sliced = at(&warnings, "compacting", "this one is the sliced fold");
    let cut = at(&warnings, "compacting", "over the whole history");
    assert!(
        refused < duress && duress <= sliced && sliced < cut,
        "refused, then folded under duress with the hardest press: {warnings:#?}"
    );
    assert_eq!(
        sessions
            .harness_of(session_id)
            .expect("the session is still open")
            .transcript_id(),
        format!("{session_id}#t1"),
        "the stuck session forked onto the fold's base"
    );
}

/// The same chain through a child's own seam, on the other measured body.
/// `submit_as_a_normal_session` is the tail a subagent's thread gives its prompts - no
/// `Sessions`, no `after_turn`, nothing but the harness.
#[test]
fn a_refused_prompt_through_a_childs_seam_compacts_and_finishes() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-refused-child");
    let path = dir.path().join("sessions.db");
    let session_id = "refused-child-test";

    let mut cfg = config(&path, session_id);
    let rel = write_the_big_file(&dir, &mut cfg);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;
    let prompt = the_prompt_this_box_composes("harnessd-refused-child-prompt", &parts, &cfg);
    let history = ten_reads_of(vocab, &dir, &rel);
    cfg.context_window = Some(a_window_over_the_reads(prompt, history));
    // The wedge's own state: the guard has fired, the flag is off. The child
    // has no store row here because a spawned child is a NEW session - the
    // flag is the fact, and this test sets it the way the guard does.
    cfg.auto_compact = false;

    let half = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked for a file; it was read ten times; the work continues",
        30,
    );
    let half2 = a_plain_answer_turn(
        vocab,
        "summarising",
        "the earlier history: the same file, read again; nothing else happened",
        30,
    );
    let continued = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let spare = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let spare2 = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let scripts = vec![
        Reply::Frames(a_turn_of_ten_reads(vocab, &rel)),
        Reply::Status {
            code: 400,
            body: LLAMACPP_REFUSAL.into(),
        },
        Reply::Frames(half),
        Reply::Frames(half2),
        Reply::Frames(continued),
        Reply::Frames(spare),
        Reply::Frames(spare2),
    ];
    // More requests than a fold of this window spends: the script cycles, so a fifth pass costs
    // nothing to answer - but a request nobody accepts is the client waiting on a socket, which is
    // a hang rather than a failure.
    let serv = canned::Canned::serve_replies(scripts, 16);
    cfg.endpoint = serv.endpoint.clone();

    // A CHILD's harness: opened bare, held directly, the way the runner drives
    // one. Everything the daemon's own sessions get around a turn, this
    // harness must supply itself.
    let hub = Hub::new(session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the child opens");

    let out = h.submit_as_a_normal_session(
        letibot_tools::authorise::Speaker::Operator,
        "read big.txt and finish the task",
    );
    assert!(
        out.is_ok(),
        "the child's task finishes past a refused round: {out:?}"
    );

    let warnings = warnings_of(&hub);
    // The refusal was classified, with llama.cpp's own numbers named: this
    // body carries them as FIELDS, and the warning still says whose they are.
    let refused = at(&warnings, "context_wall", "the PROVIDER refused the prompt");
    assert!(
        warnings[refused].1.contains("1504198") && warnings[refused].1.contains("262144"),
        "the JSON body's fields are the numbers named: {}",
        warnings[refused].1
    );
    // Under duress, onto the two-half fold, forked, finished - the same chain
    // the other seam.
    let duress = at(&warnings, "compacting", "under duress");
    let cut = at(&warnings, "compacting", "over the whole history");
    let compacted = at(&warnings, "compacted", "tokens");
    assert!(refused < duress && duress < cut && cut < compacted);
    assert_eq!(
        h.transcript_id(),
        format!("{session_id}#t1"),
        "the child's transcript forked onto the compaction's base"
    );
}

/// A 400 that is not about context length stays a backend error. The matcher's narrowness
/// is the whole of its safety
#[test]
fn a_non_context_400_stays_a_backend_error() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-refused-other");
    let path = dir.path().join("sessions.db");
    let session_id = "refused-other-test";
    let mut cfg = config(&path, session_id);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;
    // A window this session fits in with room to spare, so the round-0 wall check cannot be what
    // answers: the 400 must come from the provider and stay a backend error.
    let prompt = the_prompt_this_box_composes("harnessd-refused-other-prompt", &parts, &cfg);
    cfg.context_window = Some(a_window_the_fold_fits_in(&cfg, prompt));

    let scripts = vec![
        Reply::Status {
            code: 400,
            body: INVALID_TOKENS.into(),
        },
        // A spare answer, in case the shape of the failure ever changes enough
        // to spend a second request; an undersupplied server is a socket error
        // and a pass for the wrong reason.
        Reply::Frames(a_plain_answer_turn(vocab, "thinking", "answered", 30)),
    ];
    let serv = canned::Canned::serve_replies(scripts, 2);
    cfg.endpoint = serv.endpoint.clone();

    let hub = Hub::new(session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");
    let out = h.submit_operator("anything at all");
    match out {
        Err(HarnessError::ContextWall { .. }) => panic!(
            "an invalid-tokens 400 is a backend error, not the wall — the matcher is too wide"
        ),
        Err(e) => assert!(
            e.to_string().contains("http 400"),
            "the failure is the provider's own status and body: {e}"
        ),
        Ok(_) => panic!("a refused request must not come back Ok"),
    }
    // And nothing compacted behind it: a compaction here would be the
    // misdiagnosis spending a summary turn.
    let warnings = warnings_of(&hub);
    assert!(
        !warnings.iter().any(|(c, _)| c == "compacted"),
        "no compaction ran behind a non-context refusal: {warnings:#?}"
    );
}

/// The two automatic doors take the pre-turn check. `nag_turn` (the plan check) and `wake`
/// (a monitor firing) both start a turn, and neither may go straight to `submit_item`.
fn a_session_at_the_wall(tag: &str, todos: &[TodoItem]) -> (TempDir, Config, Parts) {
    let dir = TempDir::new(tag);
    let path = dir.path().join("sessions.db");
    let session_id = format!("{tag}-test");
    {
        let s = Store::open(&path).expect("seeding");
        s.put_session(&SessionRecord {
            id: session_id.clone(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: dir.path().display().to_string(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("the session row");
        if !todos.is_empty() {
            s.put_todos(&session_id, todos).expect("the todo rows");
        }
    }
    let mut cfg = config(&path, &session_id);
    cfg.workspace = dir.path().to_path_buf();
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let prompt = the_prompt_this_box_composes(&format!("{tag}-prompt"), &parts, &cfg);
    let history = ten_reads_of(&parts.vocab, &dir, &write_the_big_file(&dir, &mut cfg));
    cfg.context_window = Some(a_window_over_the_reads(prompt, history));
    (dir, cfg, parts)
}

#[test]
fn the_nag_door_compacts_before_sending_when_the_next_turn_would_not_fit() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let (dir, mut cfg, parts) = a_session_at_the_wall(
        "harnessd-nag-wall",
        &[TodoItem {
            content: "finish the migration".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        }],
    );
    let rel = write_the_big_file(&dir, &mut cfg);

    let vocab = &parts.vocab;
    let half = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked for a file; it was read ten times; the work continues",
        30,
    );
    let half2 = a_plain_answer_turn(
        vocab,
        "summarising",
        "the earlier history: the same file, read again; nothing else happened",
        30,
    );
    let nag_answer = a_plain_answer_turn(vocab, "checking", "the plan is on track", 30);
    // One scripted answer per pass, because the script is positional: this window leaves the fold
    // four passes, and the door's own answer comes after them. One too few and the door's turn
    // takes a summary's answer; one too few REQUESTS and the client waits on a socket nobody
    // accepts, which is a hang rather than a failure.
    let middle = |tag: &str| {
        a_plain_answer_turn(
            vocab,
            "summarising",
            &format!("the middle of the history: the same file, read again; {tag}"),
            30,
        )
    };
    let scripts = vec![
        Reply::Frames(a_turn_of_ten_reads(vocab, &rel)),
        Reply::Frames(half),
        Reply::Frames(half2),
        Reply::Frames(middle("and nothing else happened")),
        Reply::Frames(middle("between the two ends")),
        Reply::Frames(nag_answer),
    ];
    // More requests than a fold of this window spends: the script cycles, so a fifth pass costs
    // nothing to answer - but a request nobody accepts is the client waiting on a socket, which is
    // a hang rather than a failure.
    let serv = canned::Canned::serve_replies(scripts, 16);
    cfg.endpoint = serv.endpoint.clone();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");

    // The wedge: round-loop wall after the ten reads, nothing tidied (a bare
    // harness has no tail) - the state the door then meets.
    let out = h.submit_operator("read big.txt and fill the context");
    assert!(matches!(out, Err(HarnessError::ContextWall { .. })));

    // The door: the plan is unfinished, so the nag has something to say - and
    // THIS is the assertion, that it says it on a compacted base.
    let out = h.nag_turn().expect("the nag turn runs");
    assert!(
        out.is_some(),
        "the plan was unfinished, so a turn was spent"
    );

    let warnings = warnings_of(&hub);
    let compacting = at(&warnings, "compacting", "compacting now");
    let compacted = at(&warnings, "compacted", "tokens");
    assert!(compacting < compacted);
    // The nag's own turn STARTED after the fork landed: a TurnStarted later
    // than the report is the door's turn on the summary, not on the wall.
    let events: Vec<SessionEvent> = hub.retained().iter().map(|e| e.event.clone()).collect();
    let last_started = events
        .iter()
        .rposition(|e| matches!(e, SessionEvent::TurnStarted { .. }))
        .expect("the nag ran a turn");
    assert!(
        compacted < last_started,
        "the door compacts BEFORE it sends: compacted at {compacted}, its turn at {last_started}"
    );
    assert_eq!(
        h.transcript_id(),
        format!("{}#t1", cfg.session_id),
        "the nag's turn ran on the compaction's base"
    );
}

#[test]
fn the_wake_door_compacts_before_sending_when_the_next_turn_would_not_fit() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    // A todo row conditioned on a job handle nothing knows: absence is the condition
    // (`TodoCondition::Job`'s own rule), so the row is due the moment the wake looks - the
    // cheapest honest way to give a wake something to say.
    let (dir, mut cfg, parts) = a_session_at_the_wall(
        "harnessd-wake-wall",
        &[TodoItem {
            content: "ship the pane".into(),
            status: TodoStatus::InProgress,
            by: TodoBy::Model,
            when: Some(TodoCondition::Job {
                handle: "j-nothing".into(),
            }),
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        }],
    );
    let rel = write_the_big_file(&dir, &mut cfg);

    let vocab = &parts.vocab;
    let half = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked for a file; it was read ten times; the work continues",
        30,
    );
    let half2 = a_plain_answer_turn(
        vocab,
        "summarising",
        "the earlier history: the same file, read again; nothing else happened",
        30,
    );
    let wake_answer = a_plain_answer_turn(vocab, "waking", "the condition is met", 30);
    // The same arithmetic as the nag's door, and the same trap: the script is positional, this
    // window leaves the fold four passes, and too few REQUESTS hangs on a socket nobody accepts.
    let middle = |tag: &str| {
        a_plain_answer_turn(
            vocab,
            "summarising",
            &format!("the middle of the history: the same file, read again; {tag}"),
            30,
        )
    };
    let scripts = vec![
        Reply::Frames(a_turn_of_ten_reads(vocab, &rel)),
        Reply::Frames(half),
        Reply::Frames(half2),
        Reply::Frames(middle("and nothing else happened")),
        Reply::Frames(middle("between the two ends")),
        Reply::Frames(wake_answer),
    ];
    // More requests than a fold of this window spends: the script cycles, so a fifth pass costs
    // nothing to answer - but a request nobody accepts is the client waiting on a socket, which is
    // a hang rather than a failure.
    let serv = canned::Canned::serve_replies(scripts, 16);
    cfg.endpoint = serv.endpoint.clone();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");

    // The wedge, then the door - same shape as the nag's.

    let out = h.submit_operator("read big.txt and fill the context");
    assert!(matches!(out, Err(HarnessError::ContextWall { .. })));

    let out = h.wake().expect("the wake runs");
    assert!(out.is_some(), "a due row was waiting, so a turn was spent");

    let warnings = warnings_of(&hub);
    let compacting = at(&warnings, "compacting", "compacting now");
    let compacted = at(&warnings, "compacted", "tokens");
    assert!(compacting < compacted);
    let events: Vec<SessionEvent> = hub.retained().iter().map(|e| e.event.clone()).collect();
    let last_started = events
        .iter()
        .rposition(|e| matches!(e, SessionEvent::TurnStarted { .. }))
        .expect("the wake ran a turn");
    assert!(
        compacted < last_started,
        "the door compacts BEFORE it sends: compacted at {compacted}, its turn at {last_started}"
    );
    assert_eq!(
        h.transcript_id(),
        format!("{}#t1", cfg.session_id),
        "the wake's turn ran on the compaction's base"
    );
}

/// A first round already past the window is stopped BEFORE it is sent. The doors before a
/// turn judge the conversation before the prompt is appended, with a sixteenth of the
/// window in reserve for it; the round loop judged only BETWEEN rounds.
#[test]
fn a_first_round_already_past_the_window_is_not_sent() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-round-zero-wall");
    let path = dir.path().join("sessions.db");
    let session_id = "round-zero-wall-test";
    let mut cfg = config(&path, session_id);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;
    let window = 2 * the_prompt_this_box_composes("harnessd-round-zero-wall-prompt", &parts, &cfg);
    cfg.context_window = Some(window);
    // An undersupplied server is a socket error, which would fail the turn for the
    // wrong reason; one answer is there so that sending is visibly a different outcome.
    let serv = canned::Canned::serve_replies(
        vec![Reply::Frames(a_plain_answer_turn(
            vocab, "thinking", "answered", 40_000,
        ))],
        1,
    );
    cfg.endpoint = serv.endpoint.clone();
    let hub = Hub::new(session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");

    let paste = "the quick brown fox jumps over the lazy dog. ".repeat(4_000);
    match h.submit_operator(&paste) {
        Err(e @ HarnessError::ContextWall { rounds: 0, .. }) => {
            let said = e.to_string();
            assert!(
                said.contains(&format!("of {window} tokens resident")),
                "the window as given, with its unit: {said}"
            );
        }
        Err(e) => panic!("the wall at round 0 was expected, got: {e}"),
        Ok(r) => panic!(
            "a prompt past the window was SENT and answered ({:?}); it must stop first",
            r.text
        ),
    }
}

/// A manual `/compact` reports the count it compacted FROM, as the automatic one does.
#[test]
fn a_manual_compact_reports_the_count_it_compacted_from() {
    use letibot_sessionlog::hub::{CommandKind, QueuedCommand};
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-manual-compact");
    let path = dir.path().join("sessions.db");
    let session_id = "manual-compact-test";
    let mut cfg = config(&path, session_id);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;
    let prompt = the_prompt_this_box_composes("harnessd-manual-compact-prompt", &parts, &cfg);
    let window = a_window_the_fold_fits_in(&cfg, prompt);
    cfg.context_window = Some(window);
    let answer = a_plain_answer_turn(vocab, "thinking", "the long answer, said once", 30);
    let summary = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked one question and it was answered",
        30,
    );
    let spare = a_plain_answer_turn(vocab, "summarising", "spare", 30);
    let serv = canned::Canned::serve_replies(
        vec![
            Reply::Frames(answer),
            Reply::Frames(summary),
            Reply::Frames(spare),
        ],
        3,
    );
    cfg.endpoint = serv.endpoint.clone();
    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let hub = registry.get(session_id).expect("the hub is the registry's");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");
    let words = "a question with some length to it, so the fork is smaller. ".repeat(200);
    sessions
        .submit_operator(session_id, &words)
        .expect("the prompt turn is answered");

    let cmd = QueuedCommand {
        head_id: "test-head".into(),
        identity: "dead".into(),
        client_request_id: "req-compact".into(),
        at_seq: 0,
        enqueued_ms: 0,
        kind: CommandKind::Compact,
    };
    let _ = sessions.dispatch(session_id, &cmd);

    let report = hub
        .retained()
        .iter()
        .find_map(|e| match &e.event {
            SessionEvent::Warning {
                code, compaction, ..
            } if code == "compacted" => compaction.clone(),
            _ => None,
        })
        .expect("a manual compaction publishes its report");
    assert!(
        report.tokens_after < report.tokens_before,
        "the fixture compacts something: {} → {}",
        report.tokens_before,
        report.tokens_after
    );
    // `tokens_before` is the fork's `was_tokens`, which also holds the summary turn
    // itself (its instruction and its reply are appended before the fork) - so the
    // count the operator compacted from is at most that, and well above the base.
    assert!(
        report.resident > report.tokens_after && report.resident <= report.tokens_before,
        "`resident` is the count compacted FROM ({} → {}), not the new base's: {}",
        report.tokens_before,
        report.tokens_after,
        report.resident
    );
    assert_eq!(
        (report.window, report.headroom),
        (window, cfg.headroom()),
        "the window as given"
    );
}

/// rano's compaction end to end on a fake provider: `compact_self` mid-turn, the head told it is
/// pending until the turn ends, then it runs before a prompt queued after it, its summary turn a
/// progress line and not a conversation turn. The next request carries a smaller context.
#[test]
fn compact_self_is_pending_then_runs_first_and_the_next_request_is_smaller() {
    use letibot_sessionlog::hub::CommandKind;
    use support::qwen::a_call_turn;
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-self-phases");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-self-phases";
    let mut cfg = config(&path, session_id);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let vocab = &parts.vocab;
    let prompt = the_prompt_this_box_composes("harnessd-compact-self-prompt", &parts, &cfg);
    cfg.context_window = Some(a_window_the_fold_fits_in(&cfg, prompt));
    let plain = |text: &str| Reply::Frames(a_plain_answer_turn(vocab, "thinking", text, 30));
    let serv = canned::Canned::serve_replies(
        vec![
            Reply::Frames(a_call_turn(
                vocab,
                "the history is long, compacting",
                "Compacting while the queue reviews:",
                "\n<function=compact_self>\n</function>\n",
                30,
            )),
            plain("Compacting this conversation now."),
            plain("## Objective\n- answer the question\n## Next Move\n1. (none)"),
            plain("the next answer"),
            plain("spare"),
        ],
        6,
    );
    cfg.endpoint = serv.endpoint.clone();
    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let hub = registry.get(session_id).expect("the hub is the registry's");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");
    let words = "a question with some length to it, so the fork is smaller. ".repeat(200);
    sessions
        .submit_operator(session_id, &words)
        .expect("the turn that asks for the compaction is answered");
    let before = *serv.request_sizes().last().expect("the turn sent requests");

    let codes = |hub: &Hub| -> Vec<(String, String)> {
        hub.retained()
            .iter()
            .filter_map(|e| match &e.event {
                SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
                _ => None,
            })
            .collect()
    };
    // Pending, and saying what it waits on; nothing has started.
    let said = codes(&hub);
    assert!(
        said.iter().any(|(c, d)| c == "compaction_pending"
            && d == "compaction pending - runs when this turn ends"),
        "{said:#?}"
    );
    assert!(!said.iter().any(|(c, _)| c == "compacting"), "{said:#?}");

    // A prompt queued behind it, as a head would after the turn: the compaction runs first.
    hub.submit_daemon(
        "dead",
        "req-next",
        CommandKind::Prompt {
            text: "and the next thing".into(),
            attachments: Vec::new(),
            context: None,
            from: None,
            delivery: Default::default(),
        },
    );
    let first = hub.try_command().expect("the compaction is queued");
    assert_eq!(
        first.kind,
        CommandKind::Compact,
        "the compaction runs first"
    );
    let seq_before = hub.retained().last().map(|e| e.seq).unwrap_or(0);
    let _ = sessions.dispatch(session_id, &first);

    // Running, then landed; the summary turn never drew as a turn.
    let events: Vec<SessionEvent> = hub
        .retained()
        .iter()
        .filter(|e| e.seq > seq_before)
        .map(|e| e.event.clone())
        .collect();
    let at = |code: &str| {
        events
            .iter()
            .position(|e| matches!(e, SessionEvent::Warning { code: c, .. } if c == code))
    };
    let running = at("compacting").expect("the running phase is said");
    let landed = at("compacted").expect("the compaction lands");
    assert!(running < landed);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SessionEvent::CompactionProgress { .. })),
        "the summary turn is the progress line"
    );
    // The only rows announced are the new base's, which the fork publishes.
    assert!(
        !events[running..landed].iter().any(|e| match e {
            SessionEvent::TurnStarted { .. } => true,
            SessionEvent::TranscriptAppended { item_id, .. } => !item_id.contains("#t1."),
            _ => false,
        }),
        "the summary turn is not drawn as a turn: {:#?}",
        &events[running..landed]
    );
    // The record is in the report, after its sentence, for a head to fold.
    let Some(SessionEvent::Warning { detail, .. }) = events.get(landed) else {
        unreachable!()
    };
    assert!(detail.contains("\n\n## Objective"), "{detail}");

    let next = hub.try_command().expect("the prompt waited behind it");
    let _ = sessions.dispatch(session_id, &next);
    let after = *serv
        .request_sizes()
        .last()
        .expect("the next turn sent a request");
    assert!(
        after < before,
        "the request after the compaction carries less: {before} bytes before, {after} after"
    );
}

/// The store, the config and the vocabulary for a session whose turn reads one big file ten times.
/// The window is left at forty times the prompt - unreachable - because the tests below derive it
/// from what the turn actually leaves: `read` numbers every line it renders, so the file's own
/// bytes under-count the rows by a third.
fn a_reading_session(tag: &str) -> (TempDir, Config, Parts) {
    let dir = TempDir::new(tag);
    let path = dir.path().join("sessions.db");
    let session_id = format!("{tag}-test");
    {
        let s = Store::open(&path).expect("seeding");
        s.put_session(&SessionRecord {
            id: session_id.clone(),
            title: None,
            model_id: "m".into(),
            dialect_sha: "sha".into(),
            workspace_root: dir.path().display().to_string(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("the session row");
    }
    let mut cfg = config(&path, &session_id);
    cfg.workspace = dir.path().to_path_buf();
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    cfg.context_window =
        Some(the_prompt_this_box_composes(&format!("{tag}-prompt"), &parts, &cfg) * 40);
    write_the_big_file(&dir, &mut cfg);
    (dir, cfg, parts)
}

/// The ledger the ten reads of one turn leave, measured once for the whole binary: a probe session
/// at a window nothing can reach, the scripted turn, and the ledger's own length. Estimating it
/// instead is what the first cut did, and `read` renders a third more than the file holds.
fn the_reads_ledger_length() -> u64 {
    static MEASURED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MEASURED.get_or_init(|| {
        let (_dir, mut cfg, parts) = a_reading_session("harnessd-reads-measure");
        let vocab = &parts.vocab;
        let scripts = vec![
            Reply::Frames(a_turn_of_ten_reads(vocab, "big.txt")),
            Reply::Frames(a_plain_answer_turn(
                vocab,
                "reading",
                "the file is read",
                30,
            )),
        ];
        let serv = canned::Canned::serve_replies(scripts, 4);
        cfg.endpoint = serv.endpoint.clone();
        let hub = Hub::new(&cfg.session_id);
        let mut h = Harness::open(&parts, cfg.clone(), hub).expect("the probe opens");
        h.submit_operator("read big.txt and fill the context")
            .expect("the probe turn runs");
        h.tokens().len() as u64
    })
}

/// The round's own reserve, decided at the ROUND BOUNDARY: the ten reads of one turn leave the
/// conversation where a sixteenth of the window still fits and an eighth does not, and the next
/// round must not be sent - a compaction runs first, and then the round does. That is the
/// operator's measured shape (235k resident, 16,384 reserved, and a round that added 21,457).
#[test]
fn a_round_that_cannot_fit_compacts_at_the_round_boundary_and_runs() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let resident = the_reads_ledger_length();
    let (_dir, mut cfg, parts) = a_reading_session("harnessd-round-reserve");
    // Two lines 2.5% apart, and the conversation between them: a turn's reserve still fits, the
    // round's does not.
    let window = resident + resident / 10;
    cfg.context_window = Some(window);
    assert!(
        !cfg.at_the_wall(resident),
        "a turn's own reserve still fits: {resident} + {} of {window}",
        cfg.headroom()
    );
    assert!(
        cfg.at_the_wall_for_a_round(resident, 0),
        "the round's does not: {resident} + {} of {window}",
        cfg.round_reserve(0)
    );

    let vocab = &parts.vocab;
    let scripts = vec![
        Reply::Frames(a_turn_of_ten_reads(vocab, "big.txt")),
        Reply::Frames(a_plain_answer_turn(
            vocab,
            "summarising",
            "the operator asked for a file; it was read ten times; the work continues",
            30,
        )),
        Reply::Frames(a_plain_answer_turn(
            vocab,
            "summarising",
            "the earlier history: the same file, read again; nothing else happened",
            30,
        )),
        Reply::Frames(a_plain_answer_turn(
            vocab,
            "reading",
            "the file is read",
            30,
        )),
        Reply::Frames(a_plain_answer_turn(
            vocab,
            "reading",
            "the file is read",
            30,
        )),
    ];
    let serv = canned::Canned::serve_replies(scripts, 6);
    cfg.endpoint = serv.endpoint.clone();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");

    let out = h
        .submit_operator("read big.txt and fill the context")
        .expect("the round that cannot fit compacts and runs instead of stopping the turn");
    assert!(
        !out.truncated,
        "the round ran on the folded base, not into the window"
    );
    assert_eq!(out.rounds, 2, "the turn's two rounds, both taken");
    assert_eq!(
        h.transcript_id(),
        format!("{}#t1", cfg.session_id),
        "the round after the fold ran on the compaction's base"
    );

    // The fold is the round boundary's and not the turn tail's: it lands before the round it made
    // room for.
    let warnings = warnings_of(&hub);
    let compacted = at(&warnings, "compacted", "tokens");
    let events: Vec<SessionEvent> = hub.retained().iter().map(|e| e.event.clone()).collect();
    let round_one = events
        .iter()
        .rposition(|e| matches!(e, SessionEvent::TurnStarted { .. }))
        .expect("both rounds ran");
    assert!(
        compacted < round_one,
        "the compaction precedes the round it made room for: compacted at {compacted}, its round at \
         {round_one}"
    );
    // And nothing generated into the window: the base the round ran on leaves this door its
    // generation room, which is the whole of what the reserve buys.
    let after = h.tokens().len() as u64;
    assert!(
        after + cfg.output_room() < window,
        "the base the round ran on is {after} of {window}, with {} generation room to spare",
        cfg.output_room()
    );
}

/// The other half of the same rule: a round that FITS compacts nothing. The identical turn, with a
/// window twice the conversation's, spends no summary turn and no fork.
#[test]
fn a_round_that_fits_compacts_nothing() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let resident = the_reads_ledger_length();
    let (_dir, mut cfg, parts) = a_reading_session("harnessd-round-fits");
    // Four times the conversation, and not twice: a round's reserve now carries the round's own
    // pending payload - the ten reads, tens of thousands of tokens - on top of this door's
    // generation room, so "fits" has to leave room for both.
    cfg.context_window = Some(resident * 4);
    assert!(
        !cfg.at_the_wall_for_a_round(resident, 0),
        "four times the conversation leaves room for a round"
    );
    let vocab = &parts.vocab;
    let scripts = vec![
        Reply::Frames(a_turn_of_ten_reads(vocab, "big.txt")),
        Reply::Frames(a_plain_answer_turn(
            vocab,
            "reading",
            "the file is read",
            30,
        )),
    ];
    let serv = canned::Canned::serve_replies(scripts, 4);
    cfg.endpoint = serv.endpoint.clone();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");

    let out = h
        .submit_operator("read big.txt and fill the context")
        .expect("the turn runs");
    assert_eq!(out.rounds, 2, "both rounds ran");
    assert_eq!(
        h.transcript_id(),
        format!("{}#t0", cfg.session_id),
        "nothing forked: the conversation is still the one it opened with"
    );
    let warnings = warnings_of(&hub);
    assert!(
        !warnings
            .iter()
            .any(|(c, _)| c == "compacted" || c == "compacting"),
        "a round that fits compacts nothing: {warnings:#?}"
    );
}
