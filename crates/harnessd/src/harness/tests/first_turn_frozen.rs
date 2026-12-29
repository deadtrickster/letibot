//! Nothing in an early turn changes after it was sent. The late tier rides in the first user turn,
//! so a note, an instruction file or a session line that moves later is said in the latest turn and
//! the first turn keeps its bytes, across rounds and across a daemon restart.

use super::*;
use std::sync::{Arc, Mutex};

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
        std::fs::create_dir_all(p.join("ws")).unwrap();
        Scratch(p)
    }

    fn agents(&self, text: &str) {
        std::fs::write(self.0.join("ws/AGENTS.md"), text).unwrap();
    }

    fn note(&self, name: &str) {
        let dir = config(self, "scratch").project_notes();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), format!("# {name}\n\nwhat it says.\n")).unwrap();
    }

    fn drop_note(&self, name: &str) {
        std::fs::remove_file(config(self, "scratch").project_notes().join(name)).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One request: the system string with the late tier in it, and each item as its stored bytes.
#[derive(Clone)]
struct Asked {
    system: String,
    items: Vec<String>,
}

impl Asked {
    /// How many times the whole request says `what`.
    fn says(&self, what: &str) -> usize {
        self.system.matches(what).count()
            + self
                .items
                .iter()
                .map(|i| i.matches(what).count())
                .sum::<usize>()
    }
}

#[derive(Clone, Default)]
struct Sent(Arc<Mutex<Vec<Asked>>>);

impl Sent {
    fn last(&self) -> Asked {
        self.0.lock().unwrap().last().expect("a request").clone()
    }
}

impl letibot_backend::MessagesBackend for Sent {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "fleet"
    }
    fn model(&self) -> &str {
        "fleet-180b"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0.lock().unwrap().push(Asked {
            system: req.system.to_string(),
            items: req
                .items
                .iter()
                .map(|i| serde_json::to_string(i).unwrap())
                .collect(),
        });
        Ok(letibot_backend::Completion {
            text: "## Objective\n- a record of the work so far\n".into(),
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

fn config(dir: &Scratch, scratch: &str) -> Config {
    let mut cfg = Config::for_this_box(&dir.0.join("ws"));
    at_always_ask(&mut cfg);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.session_id = "s-frozen".into();
    cfg.session_scratch = Some(dir.0.join(scratch));
    cfg.vocab_gguf = None;
    cfg.seat = crate::config::Seat::Coder;
    cfg.seat_overlay = Some(crate::config::SeatOverlay::default());
    cfg.http_retries = 0;
    cfg.auto_compact = false;
    cfg.context_window = Some(262_144);
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.notes_home = Some(dir.0.join("notes"));
    cfg
}

fn open_at(dir: &Scratch, scratch: &str) -> (Harness, Sent) {
    let cfg = config(dir, scratch);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let hub = Hub::new(&cfg.session_id);
    let mut h = Harness::open(&parts, cfg, hub).expect("the session opens");
    let sent = Sent::default();
    h.provider = Some(Box::new(sent.clone()));
    (h, sent)
}

fn open(dir: &Scratch) -> (Harness, Sent) {
    open_at(dir, "scratch")
}

fn ask(h: &mut Harness, sent: &Sent, words: &str) -> Asked {
    h.submit_operator(words).expect("the turn answers");
    sent.last()
}

/// `now` begins with every byte `was` sent: what a server's prefix cache needs.
fn assert_extends(was: &Asked, now: &Asked) {
    assert_eq!(was.system, now.system, "the first user turn was rewritten");
    assert_eq!(
        was.items[..],
        now.items[..was.items.len()],
        "a row already sent was rewritten"
    );
}

/// The measured break: a package writes a note, the daemon reopens the conversation, and its next
/// request must still begin with the bytes the server holds.
#[test]
fn a_note_added_before_a_reopen_leaves_the_first_user_turn_alone() {
    let dir = Scratch::new("frozen-reopen");
    dir.note("v1-models.md");
    let (mut h, sent) = open(&dir);
    let was = ask(&mut h, &sent, "first");
    assert!(
        was.system.contains("v1-models.md"),
        "the listing holds the fixture"
    );
    drop(h);

    dir.note("doc-list-item.md");
    let (mut h, sent) = open(&dir);
    assert!(h.resumed().is_some(), "the session resumes");
    let now = ask(&mut h, &sent, "second");
    assert_extends(&was, &now);
    assert_eq!(now.says("new note: doc-list-item.md"), 1);
    assert_eq!(now.says("doc-list-item.md"), 1, "said once, and only late");

    // Said to this conversation already: neither a round nor another reopen says it again.
    drop(h);
    let (mut h, sent) = open(&dir);
    let after = ask(&mut h, &sent, "third");
    assert_extends(&now, &after);
    assert_eq!(after.says("doc-list-item.md"), 1);
}

#[test]
fn a_note_added_between_two_rounds_is_said_once_in_the_latest_turn() {
    let dir = Scratch::new("frozen-live");
    dir.note("v1-models.md");
    let (mut h, sent) = open(&dir);
    let was = ask(&mut h, &sent, "first");
    dir.note("doc-list-item.md");
    let now = ask(&mut h, &sent, "second");
    assert_extends(&was, &now);
    assert_eq!(now.says("new note: doc-list-item.md"), 1);
    let last = now.items.last().expect("the prompt");
    assert!(last.contains("second"), "the prompt stays last: {last}");
    let after = ask(&mut h, &sent, "third");
    assert_extends(&now, &after);
    assert_eq!(after.says("new note: doc-list-item.md"), 1);
}

#[test]
fn a_removed_note_and_an_edited_file_are_named_in_the_latest_turn() {
    let dir = Scratch::new("frozen-removed");
    dir.agents("rule-one\n");
    dir.note("v1-models.md");
    let (mut h, sent) = open(&dir);
    let was = ask(&mut h, &sent, "first");
    dir.drop_note("v1-models.md");
    dir.agents("rule-two\n");
    let now = ask(&mut h, &sent, "second");
    assert_extends(&was, &now);
    assert_eq!(now.says("note removed: v1-models.md"), 1);
    assert_eq!(now.says("changed: AGENTS.md"), 1);
}

/// A line of the late tier that is not a file: the reopened session's own value reaches the model
/// in the latest turn, or the model keeps using the old one.
#[test]
fn a_session_line_that_moved_at_a_reopen_is_said_in_the_latest_turn() {
    let dir = Scratch::new("frozen-line");
    let (mut h, sent) = open(&dir);
    let was = ask(&mut h, &sent, "first");
    let new = dir.0.join("other-scratch").display().to_string();
    assert!(
        was.system
            .contains(&dir.0.join("scratch").display().to_string()),
        "the late tier names the scratch: {}",
        was.system
    );
    drop(h);
    let (mut h, sent) = open_at(&dir, "other-scratch");
    let now = ask(&mut h, &sent, "second");
    assert_extends(&was, &now);
    assert!(
        now.items.iter().any(|i| i.contains(&new)),
        "{:?}",
        now.items
    );
}

/// A fold opens a new conversation: its first turn is composed from the disk, and is then as frozen
/// as the one before it.
#[test]
fn a_fold_takes_the_notes_in_and_freezes_them_again() {
    let dir = Scratch::new("frozen-fold");
    dir.note("v1-models.md");
    let (mut h, sent) = open(&dir);
    ask(&mut h, &sent, "first");
    dir.note("doc-list-item.md");
    h.compact().expect("the fold lands");
    let was = ask(&mut h, &sent, "second");
    assert!(was.system.contains("doc-list-item.md"));
    assert_eq!(was.says("new note:"), 0, "the listing already holds it");
    drop(h);

    dir.note("after-the-fold.md");
    let (mut h, sent) = open(&dir);
    let now = ask(&mut h, &sent, "third");
    assert_extends(&was, &now);
    assert_eq!(now.says("new note: after-the-fold.md"), 1);
}
