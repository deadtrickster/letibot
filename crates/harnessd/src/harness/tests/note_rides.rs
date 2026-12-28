//! A held room note (an `fyi` to all, a post that touches none of the seat's work) costs no model
//! call: it opens no turn, extends none, and is said by the next request owed for another reason.

use super::claude_children::a_box_with_claude;
use super::*;
use crate::claude_engine::Choice;
use letibot_room::chat::Reach;
use letibot_tools::mode::Mode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const ROOM: &str = "project/a156c9c34c8e";

/// What `link.rs` queues for an `fyi` that names nobody.
fn an_fyi_to_all(session: &str, seq: u64) {
    crate::room::wake::push_chat_in(
        session,
        ROOM,
        seq,
        Reach::Passing,
        format!("#{seq} [{ROOM}] from s-peer (session) to all, fyi, passing by\n> my test plan"),
        true,
    );
}

fn a_dm(session: &str, seq: u64) {
    crate::room::wake::push_chat_in(
        session,
        "dm",
        seq,
        Reach::Dm,
        format!("#{seq} [dm] from s-peer (session) to dm\n> which port?"),
        false,
    );
}

/// Answers every round in words and counts them; `during` runs inside the first one.
struct Answers {
    rounds: Arc<AtomicUsize>,
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl letibot_backend::MessagesBackend for Answers {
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
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.rounds.fetch_add(1, Ordering::SeqCst);
        if let Some(f) = self.during.lock().unwrap().take() {
            f();
        }
        Ok(letibot_backend::Completion {
            text: "5433".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 3,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A session on the byte vocabulary, so these run on a box with no GGUF.
fn a_harness(
    id: &str,
    during: Option<Box<dyn FnOnce() + Send>>,
) -> (Harness, Arc<AtomicUsize>, std::path::PathBuf) {
    let dir =
        letibot_sessionlog::testing::scratch_root().join(format!("{id}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let mut cfg = Config::for_this_box(&dir);
    at_always_ask(&mut cfg);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    cfg.provider = Some(crate::config::ProviderConfig {
        name: "deepseek".into(),
        model: None,
        api_key: Some("sk-not-used".into()),
        thinking: false,
    });
    cfg.providers_file = Some(fixture_providers(&dir));
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    let mut h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    let rounds = Arc::new(AtomicUsize::new(0));
    h.provider = Some(Box::new(Answers {
        rounds: rounds.clone(),
        during: Mutex::new(during),
    }));
    (h, rounds, dir)
}

fn rows_with(h: &Harness, needle: &str) -> usize {
    h.session
        .items
        .iter()
        .filter(|i| letibot_sessionlog::view::body_of(i).contains(needle))
        .count()
}

/// The daemon's idle pass wakes every session's thread, so a wake that finds only a note must
/// leave it in the pen and send nothing.
#[test]
fn an_fyi_to_all_opens_no_turn_and_rides_the_next_one() {
    let id = "s-note-idle";
    let (mut h, rounds, dir) = a_harness(id, None);
    assert!(
        h.job_watchers().is_some(),
        "a daemon's session has the door"
    );
    an_fyi_to_all(id, 8940);
    for _ in 0..3 {
        assert!(
            h.wake().expect("the wake runs").is_none(),
            "an fyi that names nobody opened a turn"
        );
    }
    assert_eq!(rounds.load(Ordering::SeqCst), 0, "a request was sent");
    assert_eq!(rows_with(&h, "#8940"), 0, "a row was written");
    assert_eq!(crate::room::wake::waiting(id), 1, "the note is still owed");
    assert_eq!(crate::room::wake::said_upto(id), 0, "and unacked");

    a_dm(id, 8941);
    h.wake()
        .expect("the wake runs")
        .expect("the dm opens a turn");
    assert_eq!(rounds.load(Ordering::SeqCst), 1);
    assert_eq!(rows_with(&h, "#8940"), 1, "the note rides the dm's turn");
    assert_eq!(crate::room::wake::waiting(id), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A note that lands while the last answer is written must not buy the turn another round.
#[test]
fn an_fyi_to_all_does_not_extend_a_turn_that_has_answered() {
    let id = "s-note-ending";
    let (mut h, rounds, dir) = a_harness(id, Some(Box::new(move || an_fyi_to_all(id, 8951))));
    a_dm(id, 8950);
    h.wake()
        .expect("the wake runs")
        .expect("the dm opens a turn");
    assert_eq!(
        rounds.load(Ordering::SeqCst),
        1,
        "the note bought a second round"
    );
    assert_eq!(crate::room::wake::waiting(id), 1, "the note is still owed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Claude Code reads a line written mid-turn as its next turn, so a note is not written there.
#[test]
fn an_fyi_to_all_is_not_written_to_a_running_claude_turn() {
    let (own, bin) = a_box_with_claude("note-claude");
    let id = "s-note-claude";
    let mut cfg = Config::for_this_box(own.workspace());
    cfg.mode = Mode::ALLOW_ALL_HERE;
    cfg.session_id = id.into();
    cfg.store = Some(own.workspace().join("sessions.db"));
    cfg.notes_home = Some(own.notes().to_path_buf());
    cfg.providers_file = Some(own.providers().to_path_buf());
    cfg.web_search = None;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let mut h = Harness::open(&parts, cfg, Hub::new(id)).expect("the session opens");
    let reply = h.run_on_claude(Choice::parse("claude").expect("a choice"), None, Vec::new());
    assert!(reply.ok, "{:?}", reply.lines);

    h.session
        .append_items(
            &h.engine,
            &[TranscriptItem::User {
                speaker: letibot_transcript::Speaker::Operator,
                parts: vec![UserPart::Text {
                    text: "FAKE-SLOW work".into(),
                }],
            }],
            &mut letibot_turn::events::NullSink,
        )
        .expect("the words append");
    an_fyi_to_all(id, 8960);
    // The drive loop polls every 100 ms; the turn stays open for several polls.
    let release = bin.join("release");
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(800));
        std::fs::write(release, "").expect("the fake is released");
    });
    h.claude_rounds().expect("the fake answers the turn");
    releaser.join().expect("the releaser ends");

    let told = std::fs::read_to_string(bin.join("stdin")).expect("the fake logs its stdin");
    assert!(!told.contains("#8960"), "the note was written: {told}");
    assert_eq!(crate::room::wake::waiting(id), 1, "the note is still owed");
    drop(h);
    drop(own);
}
