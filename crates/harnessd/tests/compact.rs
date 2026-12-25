//! Compaction's fork: the daemon's half of turning a summary into the new base.
//! `letibot-turn`'s `compaction.rs` asserts the summary turn itself - the cached prefix the
//! instruction, the outcome's numbers.
//!
//! Every test here runs on this binary's own box ([`hermetic`]): the box's `providers.toml` and
//! `leticode.toml` are read at open and at every settings publish, and through them a fixture's
//! doors and its probes were the operator's.

use letibot_harnessd::config::{Config, Seat, WallBasis};
use letibot_harnessd::harness::ForkTail;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::hub::Hub;
use letibot_tokencore::store::Store;
use letibot_turn::CompactionOutcome;

/// The shared fixtures: the canned turn these tests replay, and the vocabulary a harness
/// opens with.
mod support;

use support::canned;
use support::qwen::{IM_END, THINK_CLOSE, a_plain_answer_turn, ids, spoken};

const WANTED: Dialect = Dialect::Qwen;

/// This binary's own box (`letibot_testenv::isolate`): the daemon's doors off the process and every
/// XDG dir under a scratch, so no reader here reaches `~/.config/letibot` or `~/.local/share`; `HOME`
/// stays for the vocabulary. First in a test, so a late thread waits on the move instead of reading it.
fn hermetic() -> &'static std::path::Path {
    letibot_testenv::isolate()
}

fn config(store: &std::path::Path, session_id: &str) -> Config {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = WANTED;
    // This file needs the vocabulary and not the server - its own module note says so - so an
    // endpoint that does not answer is the expected state. Left at the default, the one test that
    // does reach for the endpoint walked the whole retry ladder: 1+2+4+8+16+32 seconds.
    cfg.http_retries = 0;
    // And the ladder after it: `for_this_box` carries the daemon's outage waits (1+2+5+10+30+30+30
    // minutes), so a round that fails on a dead endpoint - a named `127.0.0.1:1`, or a canned
    // server whose script ran out - is RE-TAKEN after each of those, and the test sits in them for
    // over an hour. Empty = no rungs: the turn fails where it stands, which is what every test here
    // asserts. The ladder itself is `model_outage`'s and `first_byte_retry`'s subject, and they set
    // their own.
    cfg.endpoint_waits = Vec::new();
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    // `Config::for_this_box` carries no vocabulary default any more (a daemon on the byte
    // vocabulary needs none), so a harness built here is handed the operator's `LETIBOT_VOCAB_GGUF`
    // if it is set, else the box's own GGUF - the path this file's `vocab_gguf` gate consults.
    cfg.vocab_gguf = support::vocab::gguf();
    cfg
}

/// A summary turn's outcome, as the turn crate would hand it over. The fork does
/// not know how the summary was produced and must not care.
fn outcome(summary: &str) -> CompactionOutcome {
    CompactionOutcome {
        turn_id: "test-turn".into(),
        summary: summary.into(),
        tool_calls: 0,
        truncated: false,
        cached_tokens: 0,
        reusable: 0,
        generated_tokens: 0,
        budget: None,
        fidelity: None,
    }
}

fn load_parts(cfg: &Config) -> Parts {
    Parts::load(cfg).expect("the vocabulary must load")
}

fn opened(cfg: &Config, parts: &Parts) -> Harness {
    let hub = Hub::new(&cfg.session_id);
    Harness::open(parts, cfg.clone(), hub).expect("the session must open")
}

/// This box's rendered PROMPT in the tokeniser's own count: the system prompt plus the tool schemas
/// a session here seats, which at open is the whole ledger. Every fold's arithmetic is measured
/// against it (`prefix + WRITE_ROOM + CUT_MARGIN < window` before a two-half plan exists at all), so
/// a fixture that hard-codes a window is a fixture written for one box's prompt - R520's rule.
fn box_prompt_tokens(tag: &str) -> u64 {
    let dir = TempDir::new(tag);
    let path = dir.path().join("sessions.db");
    let cfg = config(&path, tag);
    let parts = load_parts(&cfg);
    let hub = Hub::new(&cfg.session_id);
    let h = Harness::open(&parts, cfg, hub).expect("the session opens");
    h.ledger_len() as u64
}

/// A window with `room` above THIS fixture's prompt, measured and never assumed: the prompt is the
/// build's head and every tool schema it advertises, and the fixed windows this file carried were an
/// order of magnitude under it (R520's rule).
fn window_over_the_prompt(tag: &str, room: u64) -> u64 {
    box_prompt_tokens(tag) + room
}

/// The prompt folded under is the build's head and the fixture's own late tier, never the box's:
/// `for_this_box` seats no box dirs and the one config dir every box reader consults is the scratch's,
/// so a leaked user instruction file would be the one `### <file>` entry the skills index is not.
#[test]
fn the_prompt_a_compaction_test_folds_under_is_the_fixtures_and_not_the_boxs() {
    let scratch = hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-prompt");
    let cfg = config(&dir.path().join("sessions.db"), "compact-prompt-test");
    let config_home = std::path::PathBuf::from(
        std::env::var_os("XDG_CONFIG_HOME").expect("the fixture's config dir"),
    );
    for var in [
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
    ] {
        let at = std::path::PathBuf::from(std::env::var_os(var).expect(var));
        assert!(
            at.starts_with(scratch),
            "{var} is the fixture's own, not the box's: {}",
            at.display()
        );
    }

    let parts = load_parts(&cfg);
    let h = opened(&cfg, &parts);
    let seated = h.config();
    assert_eq!(
        seated.system,
        letibot_harnessd::config::head_system(),
        "the head is the build's, with no box override"
    );
    assert_eq!(
        seated.providers_file_path(),
        config_home.join("letibot/providers.toml"),
        "the one providers file any reader consults is the scratch's, which holds none"
    );
    assert!(
        seated.box_dirs.config.as_os_str().is_empty()
            && seated.box_dirs.home.as_os_str().is_empty(),
        "no box instruction file is in reach: {:?}",
        seated.box_dirs
    );
    assert!(
        seated.global_notes().as_os_str().is_empty()
            && seated.project_notes().as_os_str().is_empty(),
        "and no box or project notes"
    );
    let skills = seated.skill_dirs();
    assert!(
        skills.operator.is_empty() && skills.installed.is_empty() && skills.model.is_empty(),
        "no box skills either: {skills:?}"
    );
    let entries: Vec<&str> = seated
        .system_late
        .lines()
        .filter(|l| l.starts_with("### "))
        .collect();
    assert!(
        entries.len() == 1 && entries[0].starts_with("### skills —"),
        "the standing notes carry the build's skills index and no instruction file: {entries:?}"
    );
    assert!(
        !seated.system_late.contains(".config/letibot")
            && !seated.system_late.contains(".claude/")
            && !seated.system.contains(".config/letibot"),
        "no path under the box's config or home is in the prompt"
    );
    // And the count every window here is derived from is this fixture's, not a box's.
    assert_eq!(
        h.ledger_len() as u64,
        box_prompt_tokens("harnessd-compact-prompt-again"),
        "two fixtures on one build render one prompt"
    );
}

#[test]
fn a_compaction_fork_is_a_store_row_and_a_resume_lands_on_it() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-fork-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);
    assert_eq!(h.transcript_id(), format!("{session_id}#t0"));

    // Nothing has run yet, so the base being replaced is the prefix alone.
    let was = h.ledger_len();
    let summary = "decided A because B; changed crates/x/src/lib.rs; `cargo test` green; \
                   the open question is whether Y holds";
    let report = h
        .fork_to_summary(&outcome(summary), None, None, ForkTail::NONE)
        .expect("the fork must land");

    // (1) The store now holds two transcripts for the session, and the second is
    // the fork: same prefix, parent named, fork point recorded.
    let store = Store::open(&path).expect("reopening");
    let list = store.list_sessions().expect("listing");
    assert_eq!(list.len(), 1, "one session");
    let s = &list[0];
    assert_eq!(
        s.transcript_id.as_deref(),
        Some(report.transcript_id.as_str())
    );
    let fork = store
        .load_transcript(&report.transcript_id)
        .expect("reading the fork");
    assert_eq!(
        fork.parent_transcript_id.as_deref(),
        Some(format!("{session_id}#t0").as_str())
    );
    assert_eq!(fork.forked_at_seq, Some(report.forked_at as u32));

    // (2) The new base is the prefix plus one item, and the item carries the
    // summary verbatim inside a note that says what happened.
    let items = fork.items;
    assert_eq!(items.len(), 1, "the forked base is one item");
    let letibot_transcript::TranscriptItem::System { text, .. } = &items[0].0 else {
        panic!(
            "the forked base's item is a system update, got {:?}",
            items[0].0
        );
    };
    assert!(text.contains(summary), "the summary rides verbatim: {text}");
    assert_eq!(
        report.was_tokens, was,
        "the old base was measured before the drop"
    );
    assert!(
        report.base_tokens > report.was_tokens,
        "prefix + summary item is bigger than the empty body it replaced"
    );
    assert_eq!(h.transcript_id(), report.transcript_id);

    // (3) A resume lands on the fork, not on the parent.
    drop(h);
    let cfg2 = config(&path, session_id);
    let parts2 = load_parts(&cfg2);
    let h2 = opened(&cfg2, &parts2);
    let r = h2
        .resumed()
        .unwrap_or_else(|| panic!("a session with a fork must resume"));
    assert_eq!(r.transcript_id, report.transcript_id);
    assert_eq!(r.rows, 1, "the resumed base is the summary item alone");
    assert_eq!(h2.items().len(), 1);
    assert_eq!(h2.ledger_len(), report.base_tokens);
}

#[test]
fn a_second_compaction_forks_off_the_first_fork() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-twice");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-twice-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);

    let first = h
        .fork_to_summary(&outcome("first summary"), None, None, ForkTail::NONE)
        .expect("the first fork");
    let second = h
        .fork_to_summary(&outcome("second summary"), None, None, ForkTail::NONE)
        .expect("the second fork");
    assert_eq!(first.transcript_id, format!("{session_id}#t1"));
    assert_eq!(second.transcript_id, format!("{session_id}#t2"));
    assert_eq!(
        second.parent_id, first.transcript_id,
        "the chain, not a retry"
    );

    let store = Store::open(&path).expect("reopening");
    let items = store
        .load_transcript(&second.transcript_id)
        .expect("loading")
        .items;
    assert_eq!(items.len(), 1);
    let letibot_transcript::TranscriptItem::System { text, .. } = &items[0].0 else {
        panic!("a forked base's item is a system update");
    };
    assert!(
        text.contains("second summary") && !text.contains("first summary"),
        "each fork carries its own summary, not the previous one: {text}"
    );
}

#[test]
fn a_session_without_a_store_refuses_to_fork_by_name() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = WANTED;
    cfg.store = None;
    // `Config::for_this_box` carries no vocabulary default any more (a daemon on the byte
    // vocabulary needs none), so a harness built here is handed the operator's `LETIBOT_VOCAB_GGUF`
    // if it is set, else the box's own GGUF - the path this file's `vocab_gguf` gate consults.
    cfg.vocab_gguf = support::vocab::gguf();
    cfg.session_id = "compact-no-store".into();
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);
    let e = h
        .fork_to_summary(&outcome("anything"), None, None, ForkTail::NONE)
        .expect_err("no store, no fork");
    assert!(
        e.to_string().contains("store"),
        "the refusal names the missing store: {e}"
    );
}

/// The turn after the wall is the harness's own words, not the operator's.
/// `continue_after_wall` is what `Sessions::after_turn` calls instead of leaving the
/// operator to type "continue" after every compaction.
#[test]
fn the_continuation_after_a_wall_is_the_harnesss_own_words() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    use letibot_tools::authorise::Speaker;

    let dir = TempDir::new("harnessd-continue");
    let path = dir.path().join("sessions.db");
    let mut cfg = config(&path, "continue-test");
    cfg.endpoint = letibot_turn::Endpoint::parse("127.0.0.1:1").expect("a literal endpoint");
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);

    let out = h.continue_after_wall();
    assert!(out.is_err(), "a dead endpoint cannot answer: {out:?}");

    // The item is there, and it is a prompt: a User row that says what happened
    // and asks for the work back.
    let items = h.items();
    let last = items.last().expect("the continuation was appended");
    let letibot_transcript::TranscriptItem::User {
        parts: user_parts, ..
    } = last
    else {
        panic!("the continuation is a user item, got {last:?}");
    };
    let letibot_transcript::UserPart::Text { text } = &user_parts[0] else {
        panic!("the continuation is text, got {:?}", user_parts[0]);
    };
    // It asks for the work back from the summary, and does not name the "context wall" the context
    // check tells the model not to size by.
    assert!(
        text.starts_with("Continue from the summary above"),
        "the continuation asks for the work back: {text}"
    );
    assert!(!text.contains("context wall"), "{text}");

    // And the trail says who spoke: the harness, never the operator.
    let t = h.trail();
    let said = t
        .utterances
        .iter()
        .find(|u| u.text.contains("Continue from the summary above"))
        .expect("the continuation is in the trail");
    assert_eq!(
        said.speaker,
        Speaker::Agent,
        "the continuation must never read as the operator's words"
    );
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

/// The shape that failed the operator's automatic compaction: the stream stops with a normal `eos`
/// while the reasoning block is still open and nothing but reasoning was produced.
fn an_unfinished_reasoning_turn(
    vocab: &letibot_tokencore::Vocab,
    thought: &str,
    n_prompt: u64,
) -> Vec<canned::Frame> {
    let thought_ids = ids(vocab, thought);
    let mut frames = vec![canned::Frame::Progress {
        total: n_prompt,
        processed: n_prompt,
    }];
    frames.push(canned::Frame::Token {
        id: THINK_OPEN,
        text: "",
    });
    frames.extend(spoken(vocab, &thought_ids));
    frames.push(canned::Frame::Final {
        stop_type: "eos",
        n_decoded: (1 + thought_ids.len()) as u64,
        n_prompt,
        cache_n: 0,
    });
    frames
}

/// The salvage spending itself is still a failure the log announces. The compaction path
/// salvages a say-nothing summary turn the way the tool loop does, bounded by the engine's
/// budget.
#[test]
fn a_compaction_that_exhausts_the_salvage_still_publishes_auto_compact_failed() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    use letibot_harnessd::Sessions;
    use letibot_sessionlog::event::SessionEvent;
    use letibot_sessionlog::registry::Registry;

    let dir = TempDir::new("harnessd-compact-salvage");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-salvage-test";
    let mut cfg = config(&path, session_id);
    cfg.context_window = Some(512);
    let parts = load_parts(&cfg);
    let vocab = &parts.vocab;

    // One answered prompt turn, then unfinished compaction turns for as long as anybody asks
    let scripts = vec![
        a_plain_answer_turn(vocab, "counting", "the answer was forty-two", 20),
        an_unfinished_reasoning_turn(vocab, "mid-summary, never closed", 30),
        an_unfinished_reasoning_turn(vocab, "mid-summary, never closed", 30),
        an_unfinished_reasoning_turn(vocab, "mid-summary, never closed", 30),
        an_unfinished_reasoning_turn(vocab, "mid-summary, never closed", 30),
        an_unfinished_reasoning_turn(vocab, "mid-summary, never closed", 30),
    ];
    let serv = canned::Canned::serve_each(scripts, 6);
    cfg.endpoint = serv.endpoint.clone();

    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let hub = registry.get(session_id).expect("the hub is the registry's");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");

    // The prompt turn answers, and the automatic compaction fires after it -
    // and fails, loudly, after spending the budget.
    let out = sessions.submit_operator(session_id, "count the things");
    assert!(out.is_ok(), "the prompt turn answered: {out:?}");

    let warnings: Vec<(String, String)> = hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
            _ => None,
        })
        .collect();

    // The attempt was announced in the vocabulary that was already there, and
    // the failure followed it in the same vocabulary - no parallel event, no
    // silence.
    let attempt_at = warnings
        .iter()
        .position(|(c, _)| c == "compacting")
        .expect("the automatic compaction was announced: {warnings:?}");
    let failed_at = warnings
        .iter()
        .position(|(c, _)| c == "auto_compact_failed")
        .expect("the failed compaction was announced: {warnings:?}");
    assert!(
        attempt_at < failed_at,
        "the attempt precedes the failure: {warnings:?}"
    );
    let (_, detail) = &warnings[failed_at];
    assert!(
        detail.contains("the automatic compaction did not run"),
        "the failure says the compaction did not run: {detail}"
    );
    // What it names has been both things, so read this before changing it. This fixture's PROMPT is
    // orders of magnitude over its 512-token window - hopeless before any turn runs - so the failure
    // names the cause rather than a spent budget. The test is not about either message
    assert!(
        detail.contains("PROMPT is") && detail.contains("token window"),
        "the failure names the prompt against the window, which is the cause here: {detail}"
    );
    assert!(
        detail.contains("--context-window") || detail.contains("--system"),
        "and says what would help, since shortening the conversation would not: {detail}"
    );

    // And nothing was reduced: no fork, the transcript is the prompt turn plus
    // the instruction and the three notices, and the next `/compact` retries
    // over exactly that.
    let h = sessions
        .harness_of(session_id)
        .expect("the session is still open");
    assert_eq!(
        h.transcript_id(),
        format!("{session_id}#t0"),
        "a failed compaction forks nothing"
    );
    let items = h.items();
    let notices = items
        .iter()
        .filter(|i| {
            matches!(i, letibot_transcript::TranscriptItem::User { parts, .. }
                if matches!(&parts[..],
                    [letibot_transcript::UserPart::Text { text }]
                    // Against the constant, not a copy of its words: this test once
                    // failed for a rewording of the notice it is not about.
                    if text.as_str() == letibot_turn::UNFINISHED_REASONING_NOTICE))
        })
        .count();
    assert_eq!(
        notices, 0,
        "a compaction refused before it was attempted appends nothing: {items:?}"
    );
}

/// A compaction re-seats, so `/compact` then `/reseat` is no longer two summaries. Asking
/// for a summary of a transcript that is already nothing but a summary has nothing to
/// summarise
#[test]
fn a_compaction_forks_onto_the_prompt_the_daemon_seats_now() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-reseat");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-reseat-test";

    // A conversation opened under one prompt, and compacted under it.
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);
    // Nothing has changed since it opened, so there is nothing to re-seat and a
    // compaction keeps the prompt it is speaking. This is the common case and it
    // must stay free.
    assert!(
        h.reseat_target().expect("probing").is_none(),
        "an unchanged daemon re-seats nothing"
    );
    let first = h
        .fork_to_summary(&outcome("the first summary"), None, None, ForkTail::NONE)
        .expect("the first fork lands");
    drop(h);

    // The daemon comes back with a different system prompt - which is what a new
    // tool does to the prefix, without needing a registry this test cannot build.
    let mut cfg2 = config(&path, session_id);
    cfg2.system = format!("{}\n\nAnd one more standing instruction.", cfg2.system);
    let parts2 = load_parts(&cfg2);
    let mut h2 = opened(&cfg2, &parts2);
    // It resumed onto the STORED prompt, because that is what the tokens were
    // produced under. The conversation is still speaking the old one.
    assert_eq!(h2.transcript_id(), first.transcript_id);

    let target = h2
        .reseat_target()
        .expect("probing")
        .expect("the seated prompt differs, so there is something to re-seat onto");
    let (next_prefix, next_id) = target.clone();
    assert_ne!(
        next_id, first.transcript_id,
        "a new prefix row, not the old one"
    );

    // The compaction forks onto it - one summary, one fork, one cold prefill.
    let second = h2
        .fork_to_summary(
            &outcome("the second summary"),
            Some(&next_prefix),
            Some(&next_id),
            ForkTail::NONE,
        )
        .expect("the re-seating fork lands");
    h2.adopt_reseat(Some(target));

    // The store agrees: the fork's own prefix row is the new one.
    let store = Store::open(&path).expect("reopening");
    let fork = store
        .load_transcript(&second.transcript_id)
        .expect("reading the fork");
    assert_eq!(
        fork.parent_transcript_id.as_deref(),
        Some(first.transcript_id.as_str())
    );
    assert_eq!(fork.stable_prefix_id, next_id);

    // And this is the whole point: a `/reseat` now has nothing to do, so it
    // refuses before running a turn instead of asking for a summary of a summary.
    let said = match h2.reseat() {
        Err(e) => e.to_string(),
        Ok(_) => panic!("a re-seat after a re-seating compaction must find nothing to do"),
    };
    assert!(said.contains("nothing to re-seat"), "{said}");
    assert!(
        said.contains("every compaction now forks onto the seated prompt"),
        "the refusal says why there is nothing to do: {said}"
    );

    // A resume lands on the re-seated fork and speaks the new prompt.
    drop(h2);
    let cfg3 = config(&path, session_id);
    let parts3 = load_parts(&cfg3);
    let h3 = opened(&cfg3, &parts3);
    let r = h3.resumed().expect("a session with forks must resume");
    assert_eq!(r.transcript_id, second.transcript_id);
}

/// `/tools` names the gap between seated and announced. The head advertises every tool the build
/// ships whatever the seat seats (R602: a role narrows what can be CALLED, not what message zero
/// announces), so a fresh session's gap is the head's extras over this seat, and nothing seated is
/// ever unannounced.
#[test]
fn the_tools_listing_marks_what_the_prompt_has_never_heard_of() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-tools-listing");
    let path = dir.path().join("sessions.db");
    let session_id = "tools-listing-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let h = opened(&cfg, &parts);

    // A fresh session: the prompt was built from this registry a moment ago, so
    // nothing seated is a tool the prompt has never heard of - no row is flagged,
    // and no line says so.
    let lines = h.tools_lines();
    let said = lines.join("\n");
    assert!(said.contains("tool(s) seated in this session"), "{said}");
    assert!(
        !lines
            .iter()
            .any(|l| l.starts_with("! ") && !l.contains("announced but NO LONGER SEATED")),
        "a seated tool the prompt never announced: {said}"
    );
    assert!(
        !said.contains("NOT ANNOUNCED"),
        "and nothing is flagged: {said}"
    );
    // Every seated tool is on its own line with its access class.
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("  ") && l.contains("(read)")),
        "{said}"
    );

    // What the prompt announces and this read-only seat does not hold is the head's own extras,
    // and only those: the build's tools and the flowy door, each accounted for once.
    let stale = said
        .lines()
        .find_map(|l| {
            l.strip_prefix("! ")
                .and_then(|l| l.split_once("announced but NO LONGER SEATED: "))
                .map(|(_, names)| names.split(". The model").next().unwrap_or(names))
        })
        .unwrap_or_else(|| panic!("no announced-but-unseated line: {said}"));
    let stale: Vec<&str> = stale.split(", ").collect();
    assert!(
        !stale.is_empty(),
        "the head advertises more than a read-only seat seats: {said}"
    );
    assert!(
        stale
            .iter()
            .all(|n| letibot_tools::head::is_head_tool(n) || *n == "flowy"),
        "only the build's own tools are announced unseated: {stale:?}"
    );
    let seated = lines.iter().filter(|l| l.starts_with("  ")).count();
    assert_eq!(
        stale.len() + seated,
        letibot_tools::head::names().len() + 1,
        "the prompt announces the head and the flowy door, and the listing accounts for each: {said}"
    );
    assert!(
        said.contains("will be told the tool is unknown"),
        "and says what a call to one of them gets: {said}"
    );
}

/// The note in the new base may not claim a region was replaced while showing it.
#[test]
fn the_fork_says_what_it_carried_verbatim_and_never_claims_it_was_replaced() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-tail");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-tail-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);

    let tail = vec![
        letibot_transcript::TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: "the turn in progress".into(),
            }],
        },
        letibot_transcript::TranscriptItem::Assistant {
            text: "working on it".into(),
            tool_calls: vec![],
            truncated: false,
        },
        letibot_transcript::TranscriptItem::Assistant {
            text: "and its second half".into(),
            tool_calls: vec![],
            truncated: false,
        },
    ];
    let report = h
        .fork_to_summary(
            &outcome("## Objective\n- carry the recent past"),
            None,
            None,
            ForkTail {
                items: &tail,
                split: Some(letibot_turn::TailSplit { dropped: 2 }),
                because: "budget",
            },
        )
        .expect("the fork lands");

    assert_eq!(report.tail_items, 3, "three items went in verbatim");
    assert_eq!(report.tail_dropped, Some(2), "and two of them are missing");
    // The tail on the wire is the words, in order, with a role each - so a head
    // draws the recent past instead of parsing a count out of the note. Two agent
    // turns and one operator turn, and an empty assistant row would be no turn at all.
    assert_eq!(
        report.tail_turns,
        vec![
            letibot_sessionlog::event::CompactionTurn {
                role: "operator".into(),
                text: "the turn in progress".into()
            },
            letibot_sessionlog::event::CompactionTurn {
                role: "agent".into(),
                text: "working on it".into()
            },
            letibot_sessionlog::event::CompactionTurn {
                role: "agent".into(),
                text: "and its second half".into()
            },
        ]
    );
    assert_eq!(report.tail_because, "budget", "why this much and no more");

    let store = Store::open(&path).expect("reopening");
    let words = store
        .load_transcript(&report.transcript_id)
        .expect("reading the fork")
        .items;
    assert_eq!(words.len(), 4, "the note and the three carried items");
    let letibot_transcript::TranscriptItem::System { text, .. } = &words[0].0 else {
        panic!("the base's first item is the note");
    };
    // one sentence each, and no count: the model is told the shape of what it is
    // reading, not the arithmetic behind it.
    assert!(
        text.contains("The most recent messages follow verbatim."),
        "the tail is stated: {text}"
    );
    assert!(
        text.contains(
            "The verbatim part starts mid-exchange; its first message answers \
                      something not shown."
        ),
        "a mid-exchange start is disclosed: {text}"
    );
    assert!(!text.contains("VERBATIM"), "no shouting: {text}");
    assert!(!text.contains("item(s)"), "no count: {text}");
    assert!(
        !text.contains("everything said before this point is replaced"),
        "the note must not claim a region was replaced while the tail shows it: {text}"
    );
    // the opening says what stands in for the history, and names no transcript.
    assert!(
        text.starts_with("Earlier conversation is replaced by this summary (full history: "),
        "{text}"
    );
    assert!(
        !text.contains(&report.transcript_id) && !text.contains("proposed no tool calls"),
        "no id and no acceptance detail: {text}"
    );
    // The carried items really are the tail, in order, and not a description.
    let letibot_transcript::TranscriptItem::Assistant { text, .. } = &words[3].0 else {
        panic!("the last carried item is the assistant's");
    };
    assert_eq!(text, "and its second half");
}

/// A fork with no tail says nothing about one, and keeps the replacement
/// sentence - the local path, and every re-seat and re-ingest.
#[test]
fn a_fork_with_no_tail_claims_nothing_about_a_tail() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-notail");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-no-tail-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);

    let report = h
        .fork_to_summary(&outcome("a summary"), None, None, ForkTail::NONE)
        .expect("the fork lands");
    assert_eq!(report.tail_items, 0);
    assert_eq!(report.tail_dropped, None);

    let store = Store::open(&path).expect("reopening");
    let words = store
        .load_transcript(&report.transcript_id)
        .expect("reading the fork")
        .items;
    assert_eq!(words.len(), 1, "the note and nothing else");
    let letibot_transcript::TranscriptItem::System { text, .. } = &words[0].0 else {
        panic!("the base's first item is the note");
    };
    assert!(
        text.contains("is replaced by this summary"),
        "the ordinary local compaction replaces the history: {text}"
    );
    assert!(
        !text.contains("verbatim") && !text.contains("mid-exchange"),
        "and with no tail there is nothing to disclose: {text}"
    );
}

/// A summary the model was cut off writing says so, and what to do about it: one
/// sentence, and no line of literal spaces for a broken continuation.
#[test]
fn a_cut_off_summary_is_admitted_in_one_sentence() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-cut");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-cut-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);

    let cut = CompactionOutcome {
        truncated: true,
        ..outcome("half a summ")
    };
    let report = h
        .fork_to_summary(&cut, None, None, ForkTail::NONE)
        .expect("the fork lands");
    let store = Store::open(&path).expect("reopening");
    let words = store
        .load_transcript(&report.transcript_id)
        .expect("reading the fork")
        .items;
    let letibot_transcript::TranscriptItem::System { text, .. } = &words[0].0 else {
        panic!("the base's first item is the note");
    };
    assert!(
        text.contains(
            "The summary is incomplete (cut off); treat anything missing as unknown and check \
             with `transcript`."
        ),
        "the cut is admitted with the move that follows it: {text}"
    );
    assert!(
        !text.contains("  "),
        "no double space survives into the note the model reads: {text}"
    );
}

/// The door's call is a DEPOSIT: it lands in the transcript and nothing replies to it. The
/// three facts that make it a deposit rather than a request: the row is in `items`, so the
/// next turn reads it and no turn was started to produce it; it carries `origin
#[test]
fn a_door_call_lands_as_a_deposit_with_its_origin_and_its_size() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-door-deposit");
    let path = dir.path().join("sessions.db");
    let cfg = config(&path, "door-deposit-test");
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);
    let before = h.items().len();

    h.run_operator_call("h1-1", "read", r#"{"path":"Cargo.toml"}"#, "dead")
        .expect("the call runs and its row lands");

    let after = h.items();
    assert_eq!(after.len(), before + 1, "exactly one row");
    let letibot_transcript::TranscriptItem::ToolResult {
        call_id,
        name,
        origin,
        payload,
        ..
    } = &after[after.len() - 1]
    else {
        panic!("the door's row is a tool result: {:?}", after.last());
    };
    assert_eq!(call_id, "h1-1");
    assert_eq!(name, "read");
    // The provenance, which only this mechanism gives. Pasted into the composer the text
    // would be indistinguishable from the operator's own opinion of it; through the door it is
    // evidence supplied, and a model may weigh the two differently.
    assert_eq!(
        origin,
        &Some(letibot_transcript::CallOrigin::Operator { who: "dead".into() }),
        "the row must say the person ran it, and name them"
    );
    assert!(!payload.is_empty(), "the file's text is the payload");

    // And the size was said while the operator could still act on it. The note names the bytes
    // that reach the model and the tokens they cost - the one thing about this call they chose to
    // buy.
    let said: Vec<String> = h
        .hub()
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::SessionEvent::Warning { code, detail, .. }
                if code == "operator_call_ran" =>
            {
                Some(detail.clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 1, "one disclosure, one call: {said:#?}");
    assert!(
        said[0].contains("reach the model from its next turn"),
        "the note says what the model will read: {}",
        said[0]
    );
    assert!(
        said[0].contains("No reply is generated"),
        "and that nothing replies to it: {}",
        said[0]
    );
}

/// The transcript's own note says WHY it has no tail - and this half is the DURABLE one.
/// The `compacted` warning reaches attached heads; the store has no events table, so after
/// a restart the note in the new transcript is all a reader has.
#[test]
fn the_compaction_note_says_why_it_has_no_tail() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-why");
    let path = dir.path().join("sessions.db");
    for (because, want) in [
        // A local model's window, when it allowed no tail: too small for one, or none reported.
        // Said in the row, as the history's reasons are - the recent past being absent is a fact
        // a reader of this base needs, whatever caused it.
        (
            "window_too_small",
            "cannot hold the prompt, a record, a tail",
        ),
        ("no_window", "reports no window to size a tail to"),
        ("nothing_fits", "larger than the whole tail budget"),
        ("no_turns", "nothing to carry"),
    ] {
        // A fresh session per case, because a fork replaces the transcript and the second
        // fork would be reading the first one's note.
        let session_id = format!("compact-why-{because}");
        let cfg = config(&path, &session_id);
        let parts = load_parts(&cfg);
        let mut h = opened(&cfg, &parts);
        let report = h
            .fork_to_summary(
                &outcome("## Objective\n- nothing carried"),
                None,
                None,
                ForkTail {
                    items: &[],
                    split: None,
                    because,
                },
            )
            .expect("the fork lands");
        assert_eq!(report.tail_items, 0, "this case carries no tail");
        assert_eq!(report.tail_because, because);
        let store = Store::open(&path).expect("reopening");
        let words = store
            .load_transcript(&report.transcript_id)
            .expect("reading the fork")
            .items;
        let letibot_transcript::TranscriptItem::System { text, .. } = &words[0].0 else {
            panic!("the base's first item is the note");
        };
        assert!(
            text.contains(want),
            "a compaction with no tail did not say why ({because}): {text}"
        );
        // The fact, and not the mechanism behind it: a rule of ours is not the model's to act on.
        for ours in ["KV", "VRAM", "cache", "R27", "per mille"] {
            assert!(
                !text.contains(ours),
                "the mechanism reached the model's row ({because}, `{ours}`): {text}"
            );
        }
        assert!(
            !text.contains("follow verbatim"),
            "the note claims a tail it does not have: {text}"
        );
    }
    // And a fork that is not a compaction gets no clause at all. A re-seat passes an empty
    // `because`, and a reason for it would be a claim about a decision nobody made.
    let session_id = "compact-why-reseat";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);
    let report = h
        .fork_to_summary(&outcome(""), None, None, ForkTail::NONE)
        .expect("the re-seat lands");
    let store = Store::open(&path).expect("reopening");
    let words = store
        .load_transcript(&report.transcript_id)
        .expect("reading the fork")
        .items;
    let letibot_transcript::TranscriptItem::System { text, .. } = &words[0].0 else {
        panic!("the base's first item is the note");
    };
    for excuse in [
        "LOCAL model",
        "tail budget",
        "nothing to carry",
        "No verbatim tail",
    ] {
        assert!(
            !text.contains(excuse),
            "a re-seat got a tail's excuse (`{excuse}`): {text}"
        );
    }
}

/// A summary cut off at the length limit says so in one plain sentence. The sentence
/// carries no runs of literal spaces from line breaks without a `\`.
#[test]
fn a_cut_off_summary_says_so_without_whitespace_gaps() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-cut");
    let path = dir.path().join("sessions.db");
    let cfg = config(&path, "compact-cut-test");
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);
    let mut cut = outcome("## Objective\n- half a summ");
    cut.truncated = true;
    let report = h
        .fork_to_summary(&cut, None, None, ForkTail::NONE)
        .expect("the fork lands");
    let store = Store::open(&path).expect("reopening");
    let words = store
        .load_transcript(&report.transcript_id)
        .expect("reading the fork")
        .items;
    let letibot_transcript::TranscriptItem::System { text, .. } = &words[0].0 else {
        panic!("the base's first item is the note");
    };
    assert!(
        text.contains("The summary is incomplete (cut off)"),
        "the cut is stated: {text}"
    );
    assert!(!text.contains("  "), "no whitespace gaps: {text:?}");
}

/// A switch clears the token ratio, in BOTH directions.
#[test]
fn a_switch_clears_the_token_ratio_and_a_local_round_can_set_it() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-switch-scale");
    let path = dir.path().join("sessions.db");
    let cfg = config(&path, "switch-scale-test");
    let parts = load_parts(&cfg);
    let mut h = opened(&cfg, &parts);

    // A measurement exists - as it would after any metered round.
    h.config_mut().ledger_scale = Some((1_000_699, 671_280));
    assert!(h.config().tokens_are_converted(), "the fixture is scaled");

    // A switch that CANNOT be built changes nothing, which is this method's own promise
    // a provider whose key is missing is refused, and a scale dropped for a refusal would be
    // a change made by a thing that did not happen.
    let before = h.config().ledger_scale;
    let refused = h.set_provider(Some(letibot_harnessd::config::ProviderConfig {
        name: "deepseek".into(),
        model: None,
        // An empty key is not a key: `keys::resolve` falls through to the environment and the
        // file, and neither has one for this name in a test.
        api_key: Some(String::new()),
        thinking: false,
    }));
    if refused.is_err() {
        assert_eq!(
            h.config().ledger_scale,
            before,
            "a refused switch dropped the measurement"
        );
    }

    // A switch that CAN be built clears it. An explicit key resolves without any network
    // so this is the success path and not a mock of it.
    let line = h
        .set_provider(Some(letibot_harnessd::config::ProviderConfig {
            name: "deepseek".into(),
            model: None,
            api_key: Some("test-key-not-used-on-the-wire".into()),
            thinking: false,
        }))
        .expect("a provider with a key on the flag builds");
    assert!(!line.is_empty(), "the switch says what answers now");
    assert_eq!(
        h.config().ledger_scale,
        None,
        "the switch carried a measurement made on another model"
    );
    // And the fact is SAYABLE, the other half of the rule: a reader of an estimated number
    // must be able to tell it from a calibrated one. The carried scale stands in, NAMED, until a
    // round on the new model measures - an estimate that says whose it is.
    assert!(
        !h.config().tokens_are_unscaled(),
        "a carried measurement is not an unmeasured one"
    );
    assert!(
        matches!(h.config().wall_basis(), WallBasis::Carried(_)),
        "the count says it is the other model's measurement standing in"
    );
    assert!(
        h.config().carried_note().is_some(),
        "and every line that prints it can name that model"
    );

    // Back to local clears it too - the direction that had the live defect.
    h.set_provider(None).expect("local is not refused");
    assert_eq!(h.config().ledger_scale, None);
    // And a local session is not "unscaled" in the sense that needs saying: its two counts
    // agree by construction, so an unconverted number there is the whole truth.
    assert!(
        !h.config().tokens_are_unscaled(),
        "a local session's counts need no measurement and are not a warning"
    );
    // And a LOCAL round may set the ratio. The setter's guard must not be
    // `self.provider.is_some`, or a session that had ever been switched would run unscaled for ever.
    h.config_mut().ledger_scale = Some((1_000_699, 1_000_699));
    assert!(
        !h.config().tokens_are_unscaled(),
        "a local round's own measurement must clear the unscaled state"
    );
    assert!(
        !h.config().tokens_are_converted(),
        "a ratio of one is not a conversion: the two counts are the same number"
    );
}

/// A resumed session is checked for the wall BEFORE its first turn is sent.
#[test]
fn the_wall_is_checked_before_the_first_turn_after_a_resume() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    use letibot_harnessd::Sessions;
    use letibot_sessionlog::event::SessionEvent;
    use letibot_sessionlog::registry::Registry;

    let dir = TempDir::new("harnessd-wall-before-turn");
    let path = dir.path().join("sessions.db");
    let session_id = "wall-before-turn-test";
    let mut cfg = config(&path, session_id);
    cfg.context_window = Some(512);
    let parts = load_parts(&cfg);

    // A plain answer, because the prompt turn is the only request that fits here.
    let scripts = vec![a_plain_answer_turn(
        &parts.vocab,
        "counting",
        "forty-two",
        30,
    )];
    let serv = canned::Canned::serve_each(scripts, 4);
    cfg.endpoint = serv.endpoint.clone();

    let registry = Registry::new();
    registry
        .create(session_id, "", Sessions::wiring(&cfg))
        .expect("the session is in the registry");
    let hub = registry.get(session_id).expect("the hub is the registry's");
    let mut sessions =
        Sessions::open_first(&parts, cfg.clone(), registry.clone()).expect("the session opens");

    // Nothing has run yet: the session has just been opened, which is the state
    // a resume leaves it in, and the prompt below is its first turn.
    let out = sessions.submit_operator(session_id, "count the things");
    assert!(out.is_ok(), "the prompt turn still answers: {out:?}");

    let events: Vec<SessionEvent> = hub.retained().iter().map(|e| e.event.clone()).collect();
    let announced = events
        .iter()
        .position(|e| matches!(e, SessionEvent::Warning { code, .. } if code == "compacting"))
        .expect("the wall was announced at all");
    let started = events
        .iter()
        .position(|e| matches!(e, SessionEvent::TurnStarted { .. }))
        .expect("the turn started at all");
    assert!(
        announced < started,
        "the wall must be considered before the first turn is sent, not after it: \
         compacting at {announced}, TurnStarted at {started}"
    );
}

/// `<tool_call>` and `</tool_call>` - Qwen's own control tokens, the same ids the
/// turn crate's engine tests pin. Only this file's tool-call fixture needs them.
const TOOL_CALL_OPEN: u32 = 248058;
const TOOL_CALL_CLOSE: u32 = 248059;

/// A child's session compacts when its TOOL RESULT overruns, and finishes the task.
#[test]
fn a_child_session_compacts_on_a_tool_result_overrun_and_finishes() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    use letibot_sessionlog::event::SessionEvent;

    let dir = TempDir::new("harnessd-child-wall");
    let path = dir.path().join("sessions.db");
    let session_id = "child-wall-test";
    let mut cfg = config(&path, session_id);
    // The window that makes the tool results an overrun, sized from THIS fixture's prompt: a two-half
    // fold exists only while `prefix + WRITE_ROOM + CUT_MARGIN < window`, and the prefix is the head
    // plus every tool schema it advertises - an order of magnitude past the ~3,634 the fixed `32_768`
    // was written for, so a fixed window measures the head and not the fold (R520). The room above
    // the prefix is `WRITE_ROOM` (16,384) + `CUT_MARGIN` (8,192) plus a tail's worth.
    cfg.context_window = Some(box_prompt_tokens("harnessd-child-wall-prefix") + 24_576 + 16_000);

    // The file the child reads: 260 numbered lines, ~3950 tokens as `read` renders them, under
    // both the 200-line default cap's explicit-limit door and the 32 KiB byte cap.
    let big = dir.path().join("big.txt");
    let mut body = String::new();
    for i in 0..260 {
        body.push_str(&format!(
            "line {i}: the quick brown fox jumps over the lazy dog\n"
        ));
    }
    std::fs::write(&big, body).expect("the file to read is written");
    // The session root is this test's own temp dir, so `read` is handed a path inside it whatever
    // `TMPDIR` says - with `config`'s `/tmp` root and a `TMPDIR` elsewhere, every read was refused for
    // a reason that had nothing to do with compaction.
    cfg.workspace = dir.path().to_path_buf();
    let rel = "big.txt";

    let parts = load_parts(&cfg);
    let vocab = &parts.vocab;

    // Round zero: a BATCH of ten `read` calls, then end - one round's results push a session
    // past the wall.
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
        // Every control token besides the bodies: the think fences and, per call the two tool-call
        // fences. The accumulator counts what was streamed, so this has to agree with it exactly
        // or the turn dies in `CountMismatch` before the wall is ever reached.
        n_decoded: (spoken_ids as u64) + control,
        n_prompt: 30,
        cache_n: 0,
    });

    // The compaction's summary turns, one per pass, over scratch transcripts, then the
    // continuation's answer
    let half = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked for a file; it was read ten times; the work continues",
        30,
    );
    let half2 = a_plain_answer_turn(
        vocab,
        "summarising",
        "the operator asked for a file; it was read ten times; the work continues",
        30,
    );
    let continued = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    // Spares, in case a path through the fix asks one turn more than the three above: an
    // undersupplied server turns a scripted answer into a socket error and the test would fail
    // for a reason that is not the one under test.
    let spare = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let spare2 = a_plain_answer_turn(vocab, "resuming", "the task is finished", 30);
    let scripts = vec![round0, half, half2, continued, spare, spare2];
    let serv = canned::Canned::serve_each(scripts, 8);
    cfg.endpoint = serv.endpoint.clone();

    // A CHILD's harness: opened bare, held directly, no `Sessions` anywhere near
    // it. That is the whole of the defect's setting - everything the daemon's own
    // sessions get around a turn, this harness must supply itself.
    let hub = Hub::new(session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the child opens");

    let out = h.submit_as_a_normal_session(
        letibot_tools::authorise::Speaker::Operator,
        "read big.txt and finish the task",
    );
    assert!(
        out.is_ok(),
        "the child's task finishes past the wall: {out:?}"
    );
    assert!(
        out.as_ref().is_ok_and(|r| !r.text.is_empty()),
        "the answer is the continuation's, not a silent empty: {out:?}"
    );

    let events: Vec<SessionEvent> = hub.retained().iter().map(|e| e.event.clone()).collect();
    let at = |code: &str, text: &str| {
        events
            .iter()
            .position(|e| matches!(e, SessionEvent::Warning { code: c, detail, .. } if c == code && detail.contains(text)))
            .unwrap_or_else(|| {
                panic!("no {code} warning saying {text:?} — the child's own log:\n{events:#?}")
            })
    };
    // The overrun came from the TOOL RESULT: the wall was announced after the
    // round that ran the call, and the compaction before the next turn was sent.
    let wall = at("context_wall", "stopping this turn");
    let compacting = at("compacting", "compacting now");
    let compacted = at("compacted", "tokens");
    assert!(
        wall < compacting,
        "the wall is announced before the compaction reacts to it: {wall} < {compacting}"
    );
    assert!(
        compacting < compacted,
        "the compaction is attempted before it is reported: {compacting} < {compacted}"
    );
    // One row, and it is the report: nothing named `auto_compact` names a size any more, and the
    // cut-off sentence travels on the report.
    assert!(
        !events.iter().any(|e| matches!(
            e,
            SessionEvent::Warning { code: c, detail: d, .. }
                if c == "auto_compact" && d.contains('→')
        )),
        "an `auto_compact` row repeats the report's numbers:\n{events:#?}"
    );
    // ...and the turn that finished the task ran AFTER the compaction, on the
    // summary - a TurnStarted later than the report is the continuation.
    let last_started = events
        .iter()
        .rposition(|e| matches!(e, SessionEvent::TurnStarted { .. }))
        .expect("a turn ran after the compaction");
    assert!(
        compacted < last_started,
        "the continuation runs on the summary, after the fork: compacted at {compacted}, \
         last TurnStarted at {last_started}"
    );

    // The store row the dead child never had. The fork is what a compaction
    // leaves behind - one transcript became two - and `transcript_id` is the
    // store's own id for the new base.
    assert_eq!(
        h.transcript_id(),
        format!("{session_id}#t1"),
        "the child's transcript forked onto the compaction's base"
    );
}

/// A fork's rows REPLACE the ones the session's own view holds, and the statement that says
/// so is on the log.
#[test]
fn a_fork_replaces_the_rows_the_hub_holds_rather_than_adding_to_them() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-fork-replaces");
    let path = dir.path().join("sessions.db");
    let session_id = "fork-replaces-test";
    let cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    // The hub is kept, because the view it holds is what a late head is handed.
    let hub = Hub::new(session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session must open");

    let tail = vec![
        letibot_transcript::TranscriptItem::User {
            speaker: Default::default(),
            parts: vec![letibot_transcript::UserPart::Text {
                text: "the turn in progress".into(),
            }],
        },
        letibot_transcript::TranscriptItem::Assistant {
            text: "working on it".into(),
            tool_calls: vec![],
            truncated: false,
        },
    ];
    let carry = || ForkTail {
        items: &tail,
        split: None,
        because: "",
    };
    let first = h
        .fork_to_summary(&outcome("the first summary"), None, None, carry())
        .expect("the first fork lands");

    // The view holds what the fork put there and nothing else: the note and the rows carried.
    assert_eq!(
        hub.snapshot().items.len(),
        h.items().len(),
        "the view is the session's rows, or a late head reads a different conversation"
    );
    assert_eq!(
        hub.snapshot().items.len(),
        3,
        "the note and two carried rows"
    );

    // The order, and what it is for. The statement comes AFTER the rows it is about
    let events: Vec<letibot_sessionlog::SessionEvent> =
        hub.retained().iter().map(|e| e.event.clone()).collect();
    let said = events
        .iter()
        .position(|e| matches!(e, letibot_sessionlog::SessionEvent::TranscriptForked { .. }))
        .expect("the fork is on the log");
    let rows = events
        .iter()
        .position(|e| {
            matches!(
                e,
                letibot_sessionlog::SessionEvent::TranscriptAppended { .. }
            )
        })
        .expect("the fork's rows are on the log");
    assert!(
        rows < said,
        "the statement must come after the rows it is about: rows at {rows}, statement at {said}"
    );
    match &events[said] {
        letibot_sessionlog::SessionEvent::TranscriptForked {
            transcript_id,
            parent_id,
            context_after,
        } => {
            assert_eq!(
                transcript_id, &first.transcript_id,
                "the transcript it opened"
            );
            assert_eq!(parent_id, &first.parent_id, "and the one it replaced");
            // A local session: the ledger is the count, so the new base is exact.
            assert_eq!(
                *context_after,
                Some(letibot_sessionlog::event::ContextAfter {
                    tokens: first.base_tokens as u64,
                    estimated: false,
                }),
                "the fork sizes its new base for the header"
            );
        }
        other => panic!("the statement is not a fork: {other:?}"),
    }

    // The second fork, and this is the doubling. The first fork's three rows are in the view
    // a view that folds the second fork as a pile of appends holds six and a late head draws the
    // conversation twice.
    let second = h
        .fork_to_summary(&outcome("the second summary"), None, None, carry())
        .expect("the second fork lands");
    assert_ne!(
        second.transcript_id, first.transcript_id,
        "a second transcript"
    );
    assert_eq!(
        hub.snapshot().items.len(),
        h.items().len(),
        "the fork's rows were APPENDED to the ones they replace"
    );
    assert_eq!(
        hub.snapshot().items.len(),
        3,
        "the view holds both conversations after the second fork"
    );
    assert!(
        hub.snapshot()
            .items
            .iter()
            .all(|r| r.item_id.starts_with(&second.transcript_id)),
        "a row of the transcript that went is still in the view: {:?}",
        hub.snapshot()
            .items
            .iter()
            .map(|r| &r.item_id)
            .collect::<Vec<_>>()
    );
}

/// A turn that answers the summary instruction by proposing a tool call: the one shape a record
/// may not have, and the one this file's subject is refused for.
fn a_turn_that_proposes_a_call(
    vocab: &letibot_tokencore::Vocab,
    n_prompt: u64,
) -> Vec<canned::Frame> {
    let body = ids(
        vocab,
        "<function=read>\n<parameter=path>\n/tmp/a\n</parameter>\n</function>\n",
    );
    let mut frames = vec![canned::Frame::Progress {
        total: n_prompt,
        processed: n_prompt,
    }];
    frames.extend(spoken(vocab, &[THINK_CLOSE]));
    frames.push(canned::Frame::Token {
        id: TOOL_CALL_OPEN,
        text: "",
    });
    frames.extend(
        body.iter()
            .map(|id| canned::Frame::Token { id: *id, text: "" }),
    );
    frames.push(canned::Frame::Token {
        id: TOOL_CALL_CLOSE,
        text: "",
    });
    frames.extend(spoken(vocab, &[IM_END]));
    frames.push(canned::Frame::Final {
        stop_type: "eos",
        n_decoded: (body.len() + 4) as u64,
        n_prompt,
        cache_n: 0,
    });
    frames
}

/// A summary that proposes work instead of writing a record is refused, and the refusal may not cost
/// the conversation anything: the wall is where the prompt is already short, so a retry carrying its
/// predecessor's instruction would spend the room it is there to find. The operator is told, in one row.
#[test]
fn a_refused_summary_is_taken_back_so_the_retry_starts_where_it_did() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    use letibot_sessionlog::event::SessionEvent;

    let dir = TempDir::new("harnessd-compact-refused");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-refused-test";
    let mut cfg = config(&path, session_id);
    let parts = load_parts(&cfg);
    // One answered prompt, then refusals for as long as anybody asks: every request after the
    // first is the same turn, so whatever the salvage spends the answer is one shape.
    let mut scripts = vec![a_plain_answer_turn(
        &parts.vocab,
        "counting",
        "the answer was forty-two",
        20,
    )];
    scripts.extend((0..23).map(|_| a_turn_that_proposes_a_call(&parts.vocab, 30)));
    let serv = canned::Canned::serve_each(scripts, 24);
    cfg.endpoint = serv.endpoint.clone();

    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");
    h.submit_operator("count the things")
        .expect("the prompt turn answers");

    let before = h.items().to_vec();
    let tokens = h.ledger_len();
    assert!(
        before.len() >= 2,
        "a conversation for the wall to be about: {before:?}"
    );

    let first = h.compact();
    let said = first.err().map(|e| e.to_string());
    assert!(
        said.as_deref().is_some_and(|s| s.contains("tool call")),
        "the first attempt is refused for what the summary proposed: {said:?}"
    );
    let warnings: Vec<(String, String)> = hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning { code, detail, .. } => Some((code.clone(), detail.clone())),
            _ => None,
        })
        .collect();
    let (_, detail) = warnings
        .iter()
        .find(|(code, _)| code == "summary_refused")
        .unwrap_or_else(|| panic!("the refusal is one row on the session: {warnings:?}"));
    assert!(
        detail.contains("tool call") && detail.contains("taken back"),
        "the row says what was refused and that it was taken back: {detail}"
    );
    assert_eq!(
        h.items(),
        before,
        "the prompt the model reads is what it was before the attempt"
    );
    assert_eq!(h.ledger_len(), tokens, "and the ledger beside it agrees");

    // And the retry starts from that same state: a second refusal adds its own attempt and takes
    // it back again, so two refusals in a row are not the first one's cost plus the second's.
    let second = h.compact();
    let said = second.err().map(|e| e.to_string());
    assert!(
        said.as_deref().is_some_and(|s| s.contains("tool call")),
        "the second attempt is refused for the same reason: {said:?}"
    );
    assert_eq!(
        h.items(),
        before,
        "two refusals in a row do not grow the prompt"
    );
    assert_eq!(h.ledger_len(), tokens, "nor the ledger");
    assert_eq!(
        h.transcript_id(),
        format!("{session_id}#t0"),
        "a refused summary forks nothing"
    );
    let refusals = hub
        .retained()
        .iter()
        .filter(
            |e| matches!(&e.event, SessionEvent::Warning { code, .. } if code == "summary_refused"),
        )
        .count();
    assert_eq!(refusals, 2, "one row per attempt, and one attempt each");
}

/// A LOCAL model's fold carries the newest exchanges verbatim, sized to its window - fifteen per cent
/// of it, less the prefix, a record and a turn's room - where it carried nothing before. A window too
/// small for all four carries the record alone and says so, in the operator's row and the model's note.
#[test]
fn a_local_fold_carries_a_tail_sized_to_its_window_and_a_small_window_says_why_it_carries_none() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    use letibot_harnessd::harness::CompactReport;

    /// One exchange: a block of `lines` numbered lines, then a short reply. Its size is measured,
    /// not assumed - `fold_at` returns it - and the test checks the fixture's arithmetic.
    fn exchange(n: usize, lines: usize) -> String {
        format!(
            "prompt {n}\n{}",
            (0..lines)
                .map(|i| format!("line {i}: the quick brown fox jumps over the lazy dog\n"))
                .collect::<String>()
        )
    }
    // The fold of a three-exchange conversation on a local model at `window`, each exchange
    // `lines` long.
    fn fold_at(
        tag: &str,
        window: u64,
        lines: usize,
    ) -> (
        TempDir,
        usize,
        u64,
        usize,
        Result<CompactReport, letibot_harnessd::HarnessError>,
    ) {
        let dir = TempDir::new(tag);
        let path = dir.path().join("sessions.db");
        let mut cfg = config(&path, tag);
        cfg.context_window = Some(window);
        let parts = load_parts(&cfg);
        let one_exchange = ids(&parts.vocab, &exchange(1, lines)).len();
        let say = |n: usize| {
            a_plain_answer_turn(
                &parts.vocab,
                "thinking",
                &format!("the answer to prompt {n}"),
                30,
            )
        };
        let mut scripts: Vec<Vec<canned::Frame>> = (1..=3).map(say).collect();
        let record = "## Objective\n- three prompts were answered\n## Next Move\n1. (none)";
        scripts.push(a_plain_answer_turn(&parts.vocab, "summarising", record, 30));
        scripts.push(a_plain_answer_turn(&parts.vocab, "summarising", record, 30));
        let serv = canned::Canned::serve_each(scripts, 6);
        cfg.endpoint = serv.endpoint.clone();
        let hub = Hub::new(&cfg.session_id);
        let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");
        let prefix = h.ledger_len();
        let headroom = cfg.headroom();
        for n in 1..=3 {
            h.submit_operator(&exchange(n, lines))
                .expect("a prompt turn answers");
        }
        let report = h.compact();
        (dir, prefix, headroom, one_exchange, report)
    }

    /// The two numbers every window below is derived from: the prompt this box renders before a
    /// word is said - the system prompt and the seated tool schemas - and what one line of the
    /// fixture's block costs. A window fixed on another box is not this box's test: with the tools
    /// a daemon seats today the prefix alone is a third of `32_768`, and a fold there is an
    /// OVERRUN rather than the ordinary fold this case is about.
    fn fixture_scale(tag: &str) -> (u64, f64) {
        let dir = TempDir::new(tag);
        let path = dir.path().join("sessions.db");
        let cfg = config(&path, tag);
        let parts = load_parts(&cfg);
        let hub = Hub::new(&cfg.session_id);
        let h = Harness::open(&parts, cfg, hub).expect("the session opens");
        const PROBE: usize = 100;
        let per_line = ids(&parts.vocab, &exchange(1, PROBE)).len() as f64 / PROBE as f64;
        (h.ledger_len() as u64, per_line)
    }

    /// The line count whose block costs about `tokens` on this box's tokeniser.
    fn lines_for(per_line: f64, tokens: u64) -> usize {
        ((tokens as f64) / per_line).round().max(4.0) as usize
    }

    let (prefix_probe, per_line) = fixture_scale("harnessd-compact-local-scale");

    // A window whose room for a tail is larger than the share, so the allowance IS the share:
    // `room = W - prefix - a record (12_000) - the write room (16_384)` beats `W * 150/1_000`
    // exactly when `W > (prefix + 28_384) / 0.85`.
    const RECORD_AND_ROOM: u64 = 12_000 + 16_384;
    let window = (prefix_probe + RECORD_AND_ROOM) * 100 / 85 + 2_000;
    let share = window * 150 / 1_000;
    // And the exchanges are sized from it: two fit the share and three do not. Capped, because the
    // small window below has to still hold three of them without being an overrun.
    let one = (share * 2 / 5).min(4_000);
    let (dir, prefix, headroom, one_exchange, report) = fold_at(
        "harnessd-compact-local-tail",
        window,
        lines_for(per_line, one),
    );
    assert_eq!(
        prefix as u64, prefix_probe,
        "the fixture's prompt, measured twice: a window is only as good as this number"
    );
    let report = report.expect("the fold lands");
    let allowance = letibot_turn::local_tail_budget(Some(window), prefix as u64, headroom)
        .expect("this window allows a tail");
    let room = window.saturating_sub(prefix as u64 + 12_000 + 16_384);
    assert!(
        room > window * 150 / 1_000,
        "the fixture's prefix leaves {room}, more than the share, so the share is what binds"
    );
    assert_eq!(
        allowance,
        window * 150 / 1_000,
        "fifteen per cent of the window, whole"
    );
    // The fixture's arithmetic, measured: two exchanges fit the allowance and three do not.
    assert!(
        2 * one_exchange as u64 <= allowance && allowance < 3 * one_exchange as u64,
        "one exchange is {one_exchange} tokens against an allowance of {allowance}"
    );
    assert_eq!(report.fork.tail_because, "budget");
    assert_eq!(
        report.fork.tail_turns.len(),
        4,
        "two exchanges, a prompt and a reply each: {:?}",
        report.fork.tail_turns
    );
    assert!(
        report.fork.tail_turns[0]
            .text
            .starts_with("prompt 2\nline 0:"),
        "the tail opens on the second exchange: {:?}",
        report.fork.tail_turns[0].text
    );
    assert!(
        report
            .fork
            .tail_turns
            .iter()
            .all(|t| !t.text.starts_with("prompt 1\n")),
        "the first exchange is the record's to stand in for"
    );
    assert!(
        report
            .fork
            .tail_turns
            .iter()
            .any(|t| t.text == "the answer to prompt 3"),
        "and the newest reply is carried: {:?}",
        report.fork.tail_turns
    );
    assert!(
        (report.fork.base_tokens as u64) + headroom < window,
        "the new base leaves a turn's room: {} + {headroom} of {window}",
        report.fork.base_tokens
    );
    // The wire's shape of the tail, from the report: four turns under `budget`.
    let tail_why = report
        .fork
        .tail_why
        .as_ref()
        .expect("a compaction names its tail");
    assert_eq!(tail_why.because, "budget");
    assert_eq!(tail_why.turns.len(), 4);
    // Items, not turns: each exchange here is a prompt, a reasoning row and a reply, and the wire's
    // turns are only the words somebody said.
    assert_eq!(tail_why.carried, 6, "items");
    assert_eq!(report.fork.tail_items, 6, "and the report counts the same");
    let store = Store::open(&dir.path().join("sessions.db")).expect("reopening");
    let note = store
        .load_transcript(&report.fork.transcript_id)
        .expect("reading the fork")
        .items;
    let text = match &note[0].0 {
        letibot_transcript::TranscriptItem::System { text, .. } => text.clone(),
        other => panic!("the base's first item is the note, got {other:?}"),
    };
    assert!(
        text.contains("The most recent messages follow verbatim."),
        "{text}"
    );
    assert!(
        note.len() == 1 + 6,
        "the note and the six tail items: {}",
        note.len()
    );

    // A window that cannot hold the prefix, a record, the write room and a tail: the record alone,
    // said. It still has to be big enough that the fold is NOT an overrun, or the overrun arm
    // answers with its own `because` and this case stops being about the tail at all: its room for
    // the record (8_192) and the summary's thinking (8_000) has to fit beside three exchanges.
    let small_lines = lines_for(per_line, 1_000);
    let small = prefix_probe + 3 * 1_000 + 18_000;
    let (dir, prefix, headroom, _, report) =
        fold_at("harnessd-compact-local-small", small, small_lines);
    let report = report.expect("the fold lands");
    assert_eq!(
        letibot_turn::local_tail_budget(Some(small), prefix as u64, headroom),
        None,
        "the room left is {}",
        small.saturating_sub(prefix as u64 + 12_000 + 16_384)
    );
    assert_eq!(report.fork.tail_items, 0, "nothing verbatim");
    assert_eq!(report.fork.tail_because, "window_too_small");
    const SAID: &str = "No verbatim tail: the window cannot hold the prompt, a record, a tail and the \
                        room a turn needs, so this compaction carries the record alone.";
    // The sentence the `compacted` row draws, pinned where it is made.
    assert_eq!(
        report.fork.tail_why.as_ref().and_then(|t| t.why_line()),
        Some(SAID.to_string())
    );
    let store = Store::open(&dir.path().join("sessions.db")).expect("reopening");
    let note = store
        .load_transcript(&report.fork.transcript_id)
        .expect("reading the fork")
        .items;
    let text = match &note[0].0 {
        letibot_transcript::TranscriptItem::System { text, .. } => text.clone(),
        other => panic!("the base's first item is the note, got {other:?}"),
    };
    assert!(
        text.contains(SAID),
        "the model's note is the durable one, and says the same: {text}"
    );
    assert_eq!(note.len(), 1, "the record alone: {}", note.len());
}

/// The summary request goes out with thinking off and an ordinary turn's with it on, through the real
/// Qwen renderer: the ordinary lead opens `<think>`, and the summary's is the template's own non-thinking
/// prompt, `<think>\n\n</think>\n\n` - what the ledger renders for a turn with no reasoning.
#[test]
fn the_summary_request_carries_the_templates_own_non_thinking_lead_and_an_ordinary_turn_opens_the_block()
 {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };

    let dir = TempDir::new("harnessd-compact-lead");
    let path = dir.path().join("sessions.db");
    let mut cfg = config(&path, "compact-lead-test");
    // The fixed `40_000` was a fold's room above a ~3,634-token prompt; this build's head alone is
    // an order of magnitude past it, so the room is measured above the prompt.
    cfg.context_window = Some(window_over_the_prompt(
        "harnessd-compact-lead-scale",
        24_576 + 16_000,
    ));
    let parts = load_parts(&cfg);
    let record = "## Objective\n- one prompt was answered";
    let scripts = vec![
        a_plain_answer_turn(&parts.vocab, "counting", "the answer was forty-two", 20),
        a_plain_answer_turn(&parts.vocab, "summarising", record, 30),
        a_plain_answer_turn(&parts.vocab, "summarising", record, 30),
    ];
    let serv = canned::Canned::serve_each(scripts, 4);
    cfg.endpoint = serv.endpoint.clone();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg.clone(), hub.clone()).expect("the session opens");
    h.submit_operator("count the things")
        .expect("the prompt turn answers");
    h.compact().expect("the fold lands");

    let bodies = serv.request_bodies();
    assert_eq!(bodies.len(), 2, "one turn, one summary: {}", bodies.len());
    let lead_of = |body: &[u8]| {
        let v: serde_json::Value =
            serde_json::from_slice(body).expect("the completion body is JSON");
        let ids: Vec<u32> = v["prompt"]
            .as_array()
            .expect("token ids")
            .iter()
            .map(|t| t.as_u64().expect("an id") as u32)
            .collect();
        let tail: Vec<u32> = ids[ids.len().saturating_sub(12)..].to_vec();
        parts
            .vocab
            .detokenize(&tail, true)
            .expect("the lead decodes")
    };
    let ordinary = lead_of(&bodies[0]);
    let summary = lead_of(&bodies[1]);
    assert!(
        ordinary.ends_with("<|im_start|>assistant\n<think>\n"),
        "the ordinary lead opens the block: {ordinary:?}"
    );
    assert!(
        summary.ends_with("<|im_start|>assistant\n<think>\n\n</think>\n\n"),
        "the summary's is the template's non-thinking prompt: {summary:?}"
    );
}

/// A fold whose newest tool result is larger than the whole tail budget: the exchange is carried
/// with the call's body standing as a one-line stub the record's map names, and the base it makes
/// is under the wall.
///
/// At the time of writing this was the reported defect on lab2x1: `plan_tail` answers `Split` (or
/// `None`) when one item is larger than the allowance, so the tool result the turn was inside was
/// DROPPED and the fold's row said `nothing dropped` - a session carried out of its own exchange by
/// a large `read`, with no line saying the result was gone.
#[test]
fn a_fold_whose_newest_tool_result_exceeds_its_tail_budget_cuts_the_body_and_keeps_the_call() {
    hermetic();
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    // The room the fixed `40_000` left the ~3,634-token prompt it was written for, above a prompt the
    // head made an order of magnitude larger: WRITE_ROOM + CUT_MARGIN and a tail's 3_000. The read
    // stays under the fold's clip ceiling (a quarter of the window, in bytes) and over that allowance
    // - a couple of hundred lines, not the 600 this carried, which the fold clips and summarises off
    // to one side with no tail at all.
    let window = window_over_the_prompt("harnessd-fold-cuts-a-body-scale", 31_384);
    let dir = TempDir::new("harnessd-fold-cuts-a-body");
    let path = dir.path().join("sessions.db");
    let mut cfg = config(&path, "fold-cuts-a-body");
    cfg.context_window = Some(window);
    // The file the call reads, from the session's own root: `read` is handed a path inside it
    // whatever `TMPDIR` says.
    const LINES: usize = 200;
    let mut body = String::new();
    for i in 0..LINES {
        body.push_str(&format!(
            "line {i}: the quick brown fox jumps over the lazy dog\n"
        ));
    }
    std::fs::write(dir.path().join("big.txt"), &body).expect("the file is written");
    cfg.workspace = dir.path().to_path_buf();
    let headroom = cfg.headroom();
    let parts = load_parts(&cfg);
    let vocab = &parts.vocab;
    // One exchange: the operator asks, the model reads the file, and it answers.
    let call = format!(
        "\n<function=read>\n<parameter=path>\nbig.txt\n</parameter>\n\
         <parameter=limit>\n{LINES}\n</parameter>\n</function>\n"
    );
    let scripts = vec![
        support::qwen::a_call_turn(vocab, "thinking", "reading it", &call, 30),
        a_plain_answer_turn(vocab, "thinking", "I have read the file", 60),
        a_plain_answer_turn(
            vocab,
            "summarising",
            "## Objective\n- read the file\n## Next Move\n1. (none)",
            30,
        ),
        a_plain_answer_turn(vocab, "resuming", "done", 30),
    ];
    let serv = canned::Canned::serve_each(scripts, 8);
    cfg.endpoint = serv.endpoint.clone();
    let mut h = opened(&cfg, &parts);
    // The prefix alone, read before the turn appends anything: the allowance is measured against it.
    let prefix = h.ledger_len() as u64;
    h.submit_operator("read big.txt")
        .expect("the round makes the call and answers");
    // What the fixture is: the result is BIGGER than the whole verbatim tail this door allows.
    let allowance = letibot_turn::local_tail_budget(Some(window), prefix, headroom)
        .expect("this window allows a tail");
    let big = h
        .items()
        .iter()
        .find_map(|i| match i {
            letibot_transcript::TranscriptItem::ToolResult { payload, .. } => {
                Some((ids(vocab, payload).len() as u64, payload.len()))
            }
            _ => None,
        })
        .expect("the round appended the read's result");
    assert!(
        big.0 > allowance,
        "the fixture's result is {} tokens against an allowance of {allowance}",
        big.0
    );

    let report = h.compact().expect("the fold lands");
    assert!(
        report.fork.tail_items > 0,
        "the exchange is carried: {:?}",
        report.fork.tail_turns
    );
    // The base's own rows are the instrument a body needs: `tail_turns` is the words somebody said,
    // and a tool result is not one of those.
    let store = Store::open(&path).expect("reopening");
    let base = store
        .load_transcript(&report.fork.transcript_id)
        .expect("reading the fork")
        .items;
    let stub = base
        .iter()
        .find_map(|(item, _, _)| match item {
            letibot_transcript::TranscriptItem::ToolResult { name, payload, .. }
                if name == "read" =>
            {
                Some(payload.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "the call's own result is in the base: {:?}",
                base.iter().map(|(i, _, _)| i.clone()).collect::<Vec<_>>()
            )
        });
    assert!(
        stub.starts_with("[evicted before this record was written"),
        "the body stands as a stub, not as itself and not as nothing: {stub}"
    );
    assert!(
        stub.contains("`read`")
            && stub.contains(&format!("{} byte(s) of body", big.1))
            && stub.contains("kept as `"),
        "the stub names the call, the size of what it stands for ({} bytes) and where the body \
         went: {stub}",
        big.1
    );
    assert!(
        base.iter().any(|(i, _, _)| matches!(
            i,
            letibot_transcript::TranscriptItem::User { parts, .. }
                if parts.iter().any(|p| matches!(p, letibot_transcript::UserPart::Text { text } if text.contains("read big.txt")))
        )),
        "and the prompt that asked for it is carried, so the stub answers something present"
    );
    // The row says what it cut, and the base it made fits.
    let judged = report.fork.judged.expect("the fold was judged");
    assert_eq!(judged.cut.bodies, 1, "one body was cut: {judged:?}");
    assert!(judged.cut.freed > 0, "and it freed room: {judged:?}");
    assert!(judged.fits(), "the base it made fits: {judged:?}");
    assert!(
        (report.fork.base_tokens as u64) + headroom < window,
        "and it leaves the next round its room: {} + {headroom} of {window}",
        report.fork.base_tokens
    );
    // And the record carries the map that names where the body went.
    let letibot_transcript::TranscriptItem::System { text, .. } = &base[0].0 else {
        panic!("the base's first item is the note");
    };
    assert!(
        text.contains("What was evicted before this record was written"),
        "the record carries the map: {text}"
    );
    assert!(
        text.contains("`read`") && text.contains("too large for the room"),
        "and the line says why the body is not there: {text}"
    );
}

/// A fold's base holds the record, then the facts the harness read off the tool results and the
/// store, then the eviction map; a second fold carries the first fold's facts.
#[test]
fn the_base_holds_the_record_then_the_harness_facts_then_the_map() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-compact-facts");
    let path = dir.path().join("sessions.db");
    let session_id = "compact-facts-test";
    let mut cfg = config(&path, session_id);
    cfg.workspace = dir.path().to_path_buf();
    cfg.seat = Seat::Leticode;
    cfg.allow_bash = true;
    let parts = load_parts(&cfg);
    let vocab = &parts.vocab;
    let bash = |command: &str| {
        format!("\n<function=bash>\n<parameter=command>\n{command}\n</parameter>\n</function>\n")
    };
    let status = || {
        support::qwen::a_call_turn(
            vocab,
            "where am I",
            "looking",
            &bash(
                "printf '%s %s\\n' '##' 'ik/facts-test' '1a2b3c4' 'the base'; : git status git log",
            ),
            30,
        )
    };
    // Twice: a leticode seat's warm request takes the first script, and a second status call
    // where no warm runs changes no fact.
    let scripts = vec![
        status(),
        status(),
        support::qwen::a_call_turn(
            vocab,
            "commit",
            "committing",
            &bash(
                "echo '[ik/facts-test 5d6e7f8] add the facts'; \
                 echo ' 2 files changed, 9 insertions(+)'; : git commit",
            ),
            60,
        ),
        a_plain_answer_turn(vocab, "done", "committed", 90),
    ];
    let serv = canned::Canned::serve_each(scripts, 8);
    cfg.endpoint = serv.endpoint.clone();
    let mut h = opened(&cfg, &parts);
    h.submit_operator("commit it")
        .expect("the round makes both calls and answers");
    Store::open(&path)
        .expect("the store")
        .put_job(
            session_id,
            &letibot_tokencore::store::JobRecord {
                handle: "j7".into(),
                command: "cargo test -p letibot-turn".into(),
                how: String::new(),
                state: "signalled 9".into(),
                produced: 0,
                elapsed_ms: 500,
                redirect: None,
            },
        )
        .expect("a job row");
    h.note_evicted(&[letibot_turn::evict::Unit {
        id: "k0".into(),
        call_id: "c0".into(),
        tool: "read".into(),
        named: "big.txt".into(),
        why: letibot_turn::evict::Why::TooLarge,
        gone: 10,
        bytes: 10,
    }]);

    let record = "## Objective\n- commit the facts";
    let first = h
        .fork_to_summary(&outcome(record), None, None, ForkTail::NONE)
        .expect("the first fork");
    let store = Store::open(&path).expect("reopening");
    let base = store
        .load_transcript(&first.transcript_id)
        .expect("loading")
        .items;
    let letibot_transcript::TranscriptItem::System { text, .. } = &base[0].0 else {
        panic!("the base's first item is the note");
    };
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle} is in the base: {text}"))
    };
    assert!(
        at(record) < at(letibot_turn::FACTS_HEADER)
            && at(letibot_turn::FACTS_HEADER) < at("What was evicted before this record"),
        "record, facts, map: {text}"
    );
    for needle in [
        "- branch: `ik/facts-test`",
        "- base: `1a2b3c4` the base",
        "- `5d6e7f8` add the facts - 2 files changed, 9 insertions(+)",
        "- `j7`: signalled 9 (`cargo test -p letibot-turn`)",
    ] {
        assert!(text.contains(needle), "{needle}: {text}");
    }

    let second = h
        .fork_to_summary(
            &outcome("## Objective\n- carry on"),
            None,
            None,
            ForkTail::NONE,
        )
        .expect("the second fork");
    let base = store
        .load_transcript(&second.transcript_id)
        .expect("loading")
        .items;
    let letibot_transcript::TranscriptItem::System { text, .. } = &base[0].0 else {
        panic!("the base's first item is the note");
    };
    assert!(!text.contains("commit the facts"), "{text}");
    for needle in [
        "- branch: `ik/facts-test`",
        "- `5d6e7f8` add the facts",
        "- `j7`: signalled 9",
    ] {
        assert!(
            text.contains(needle),
            "the second fold kept {needle}: {text}"
        );
    }
}
