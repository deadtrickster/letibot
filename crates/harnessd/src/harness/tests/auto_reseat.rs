//! A session no person answers moves onto the current prompt before its turn; the operator's own
//! session keeps the card. A change to the standing notes does neither: it is a tail row, and the
//! section folds in at the next base rebuild. Byte vocabulary, temp stores, a provider that answers
//! without a server.

use super::*;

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

#[derive(Clone, Default)]
struct Asked(Arc<std::sync::atomic::AtomicUsize>);

struct Answers(Asked);

impl letibot_backend::MessagesBackend for Answers {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "not-called"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        _req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(letibot_backend::Completion {
            text: "done".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 1,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// The review queue's own session id for some workspace key.
const QUEUE: &str = "s-gatekeeper-0123456789ab";

/// What each round was SENT, as the model reads it: the prompt's system bytes and the rows under
/// them. The cache question is a question about these bytes, so a fixture records them rather than
/// trusting the harness's own story about the prompt.
#[derive(Clone, Default)]
struct Sent(Arc<std::sync::Mutex<Vec<(String, usize)>>>);

struct Recorded(Sent);

impl letibot_backend::MessagesBackend for Recorded {
    fn caps(&self) -> letibot_backend::BackendCaps {
        letibot_backend::BackendCaps::METERED_API
    }
    fn name(&self) -> &str {
        "deepseek"
    }
    fn model(&self) -> &str {
        "not-called"
    }
    fn authority(&self) -> String {
        "a fake provider".into()
    }
    fn complete(
        &self,
        req: &letibot_backend::TurnRequest<'_>,
        _on_delta: &mut dyn FnMut(&letibot_backend::Delta) -> letibot_backend::StreamFlow,
    ) -> Result<letibot_backend::Completion, letibot_backend::BackendError> {
        self.0
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((req.system.to_string(), req.items.len()));
        Ok(letibot_backend::Completion {
            text: "done".into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish: letibot_backend::Finish::Stop,
            cost: letibot_backend::TurnCost {
                meter: letibot_backend::Meter::Metered,
                prompt_tokens: 10,
                cached_tokens: 0,
                generated_tokens: 1,
                wall_ms: 1,
                micros_usd: None,
            },
            raw_usage: None,
            thoughts: Vec::new(),
        })
    }
}

/// A session on `dir`'s store, opened with `system` as the base prompt when given.
fn open(dir: &Scratch, id: &str, system: Option<&str>) -> Harness {
    open_pinned(dir, id, system, &[])
}

/// [`open`] with the operator's `[skills] pin` set to `pins`.
fn open_pinned(dir: &Scratch, id: &str, system: Option<&str>, pins: &[&str]) -> Harness {
    let (mut h, _) = opened(dir, id, system, pins);
    h.provider = Some(Box::new(Answers(Asked::default())));
    h
}

/// [`open_pinned`] whose provider RECORDS what it was sent, and the record handed back with the
/// session - the bytes the cache question is about.
fn open_recording(dir: &Scratch, id: &str) -> (Harness, Sent) {
    let (mut h, sent) = opened(dir, id, None, &[]);
    h.provider = Some(Box::new(Recorded(sent.clone())));
    (h, sent)
}

/// The session, and the box its rounds' prompts would be recorded in.
fn opened(dir: &Scratch, id: &str, system: Option<&str>, pins: &[&str]) -> (Harness, Sent) {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.0.join("sessions.db"));
    cfg.session_id = id.into();
    cfg.vocab_gguf = None;
    at_always_ask(&mut cfg);
    if let Some(system) = system {
        cfg.system = system.into();
    }
    cfg.leticode.skills.pin = pins.iter().map(|p| (*p).to_string()).collect();
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    // A registry that knows the session, so the card it is handed can be read back.
    let hub = Hub::new(id);
    let registry = letibot_sessionlog::registry::Registry::of(hub.clone());
    let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry)
        .expect("the session opens");
    (h, Sent::default())
}

/// A session whose stored prompt an older build composed: one turn under `old`, then reopened
/// on this build's default prompt.
fn stale_session(dir: &Scratch, id: &str) -> Harness {
    let mut h = open(
        dir,
        id,
        Some("You are an assistant an older build described."),
    );
    h.submit_operator("first").expect("the first turn runs");
    drop(h);
    open(dir, id, None)
}

fn reseat_rows(h: &Harness) -> Vec<String> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => parts.iter().find_map(|p| match p {
                UserPart::Text { text } if text.starts_with("[reseat] ") => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

fn warned(h: &Harness, code: &str) -> Vec<String> {
    h.hub
        .retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn every_seat_states_what_a_stale_prompt_does() {
    use crate::config::{OnStale, Seat};
    for seat in Seat::ALL {
        let want = match seat {
            Seat::Gatekeeper | Seat::NotesKeeper => OnStale::Reseat,
            Seat::Shadow => OnStale::Exempt,
            _ => OnStale::Ask,
        };
        assert_eq!(seat.on_stale(), want, "{}", seat.as_str());
        assert_eq!(
            Seat::parse(seat.as_str()),
            Ok(seat),
            "ALL lists a real seat"
        );
    }
}

#[test]
fn the_queue_session_on_a_stale_prompt_reseats_before_its_turn() {
    let dir = Scratch::new("auto-reseat-queue");
    let mut h = stale_session(&dir, QUEUE);
    assert_eq!(h.config().on_stale(), crate::config::OnStale::Reseat);
    assert!(
        h.session_registry.stale_for_model(QUEUE).is_none(),
        "a session that reseats is not told the update is the person's"
    );
    h.submit_operator("review this").expect("the turn runs");
    assert_eq!(reseat_rows(&h).len(), 1, "{:#?}", h.items());
    let said = warned(&h, "reseated");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("reseated: the system instructions changed"),
        "{said:?}"
    );
    // The model's line opens the turn, before the words that started it.
    let last_user: Vec<String> = h
        .items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => parts.iter().find_map(|p| match p {
                UserPart::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect();
    let n = last_user.len();
    assert!(last_user[n - 2].starts_with("[reseat] ") && last_user[n - 1] == "review this");
    // The first turn's row came across with the conversation.
    assert!(last_user.iter().any(|t| t == "first"), "{last_user:?}");

    h.submit_operator("again").expect("the next turn runs");
    assert_eq!(
        reseat_rows(&h).len(),
        1,
        "a current prompt is not reseated again"
    );
}

#[test]
fn an_operator_session_keeps_the_card_and_its_prompt() {
    let dir = Scratch::new("auto-reseat-operator");
    let id = "s-operator-stale";
    let mut h = stale_session(&dir, id);
    assert_eq!(h.config().on_stale(), crate::config::OnStale::Ask);
    assert!(
        h.session_registry.stale_prefix(id).is_some(),
        "the operator is shown the card"
    );
    h.submit_operator("carry on").expect("the turn runs");
    assert!(reseat_rows(&h).is_empty(), "{:#?}", h.items());
    assert!(warned(&h, "reseated").is_empty());
    assert!(h.session_registry.stale_prefix(id).is_some());
}

#[test]
fn a_prompt_that_moves_while_the_session_runs_is_caught_at_the_next_turn() {
    let dir = Scratch::new("auto-reseat-live");
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("one").expect("the first turn runs");
    assert!(reseat_rows(&h).is_empty(), "a fresh session is current");
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    h.submit_operator("two").expect("the second turn runs");
    assert_eq!(reseat_rows(&h).len(), 1, "{:#?}", h.items());
    assert!(h.prefix.system.contains("A rule read live."));
}

#[test]
fn the_switch_turns_the_reseat_back_into_the_card() {
    let dir = Scratch::new("auto-reseat-off");
    let mut h = open(&dir, QUEUE, None);
    h.cfg.leticode.sessions.auto_reseat = Some(false);
    assert_eq!(h.config().on_stale(), crate::config::OnStale::Ask);
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    h.submit_operator("one").expect("the turn runs");
    assert!(reseat_rows(&h).is_empty());
}

#[test]
fn a_refused_reseat_runs_on_the_old_prompt_and_is_said_once() {
    let dir = Scratch::new("auto-reseat-refused");
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("one").expect("the first turn runs");
    // The new prompt cannot be recorded: its table is moved away under the harness.
    let other = Store::open_private(&dir.0.join("sessions.db")).expect("a connection of its own");
    other
        .connection_of("stable_prefix")
        .execute_batch("ALTER TABLE stable_prefix RENAME TO stable_prefix_away")
        .expect("the table moves away");
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    let old = h.prefix.clone();
    assert!(
        h.auto_reseat_before_turn(false).is_none(),
        "nothing to open with"
    );
    assert!(h.auto_reseat_before_turn(false).is_none(), "and no retry");
    // The table is back, so a turn can be stored; the same target is still not retried.
    other
        .connection_of("stable_prefix")
        .execute_batch("ALTER TABLE stable_prefix_away RENAME TO stable_prefix")
        .expect("the table comes back");
    h.submit_operator("two")
        .expect("the turn runs on the old prompt");
    assert!(reseat_rows(&h).is_empty());
    assert_eq!(h.prefix, old);
    assert_eq!(warned(&h, "auto_reseat_failed").len(), 1);
}

/// The skill pins ride the late tier with the standing notes, so a reopened session keeps
/// the fixed head and the late tier it was seated with: a new pin waits for a base rebuild.
fn repinned(dir: &Scratch, id: &str) -> Harness {
    let mut h = open(dir, id, None);
    h.submit_operator("first").expect("the first turn runs");
    drop(h);
    let h = open_pinned(dir, id, None, &["ghost-skill"]);
    assert_eq!(h.prefix.system, crate::config::head_system());
    assert!(
        !h.config().system.contains("`ghost-skill`"),
        "the head carries no pin"
    );
    assert!(
        !h.prefix.system.contains("`ghost-skill`"),
        "and the pin is not in the head bytes either"
    );
    assert!(
        !h.late_system().contains("`ghost-skill`"),
        "the reopen speaks the late tier it was seated with: {}",
        h.late_system()
    );
    h
}

#[test]
fn a_changed_skill_pin_is_not_sent_until_the_rebuild() {
    let dir = Scratch::new("auto-reseat-pin");
    let mut h = repinned(&dir, QUEUE);
    let was = h.prefix.clone();
    let id = h.prefix_id.clone();
    h.submit_operator("review this").expect("the turn runs");
    assert!(
        reseat_rows(&h).is_empty(),
        "a pin is a note, and a note is never a re-seat: {:#?}",
        h.items()
    );
    assert!(warned(&h, "reseated").is_empty(), "nothing was re-seated");
    assert_eq!(h.prefix, was, "the prompt is byte for byte what it was");
    assert_eq!(h.prefix_id, id, "and no new prefix row was written");
    assert!(
        notes_rows(&h).is_empty(),
        "and nothing was announced: the pin was never in the head: {:#?}",
        h.items()
    );
    h.submit_operator("again").expect("the next turn runs");
    assert!(notes_rows(&h).is_empty(), "{:#?}", h.items());
    // A pin lives in the late tier, so the head never moves for it: no re-seat exists to take.
    assert!(
        h.reseat_target().expect("probing").is_none(),
        "a pin change moves nothing in the head"
    );
    assert!(!h.late_system().contains("`ghost-skill`"));
    h.compact().expect("the compaction runs");
    assert!(!h.prefix.system.contains("`ghost-skill`"));
    assert!(
        h.late_system().contains("`ghost-skill`"),
        "the rebuild seats the pin: {}",
        h.late_system()
    );
}

#[test]
fn a_changed_skill_pin_gives_an_operator_session_no_card() {
    let dir = Scratch::new("auto-reseat-pin-operator");
    let id = "s-operator-pin";
    let mut h = repinned(&dir, id);
    assert_eq!(
        h.session_registry.stale_prefix(id),
        None,
        "a pin is in the late tier and the head is frozen, so there is no stale prompt"
    );
    let old = h.prefix.clone();
    h.submit_operator("carry on").expect("the turn runs");
    assert!(reseat_rows(&h).is_empty(), "{:#?}", h.items());
    assert_eq!(h.prefix, old, "the operator's prompt is theirs to move");
}

#[test]
fn an_unchanged_reopen_has_no_card() {
    let dir = Scratch::new("auto-reseat-same");
    let id = "s-operator-same";
    let mut h = open(&dir, id, None);
    h.submit_operator("first").expect("the first turn runs");
    drop(h);
    let h = open(&dir, id, None);
    assert_eq!(h.session_registry.stale_prefix(id), None);
}

/// Every row the harness wrote as a mid-conversation SYSTEM UPDATE, which is what a notes change
/// is delivered as - `SystemOrigin::Bootstrap` is message 0 and not this. A compaction writes one
/// of these too (its summary note), so the notes rows are counted apart.
fn updates(h: &Harness) -> Vec<String> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::System {
                text,
                origin: SystemOrigin::Update,
            } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The rows that say the standing notes moved.
fn notes_rows(h: &Harness) -> Vec<String> {
    updates(h)
        .into_iter()
        .filter(|t| t.starts_with("Standing notes updated"))
        .collect()
}

/// A note written mid-conversation is NOT a re-seat and NOT a row: message 0 is the bytes the
/// session was seated with, and the notes index is re-read where a base rebuild happens (a
/// compaction, a re-seat). The defect this pins: the notes section was re-read before every turn,
/// so a note the model had never been given was announced as a prompt change - and a session that
/// wrote its own notes reseated at its next turn, a full re-prefill (measured: 219 102 tokens, 85 s).
#[test]
fn a_changed_note_is_not_sent_and_is_not_announced() {
    let dir = Scratch::new("note-row");
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();
    let (mut h, sent) = open_recording(&dir, QUEUE);
    h.submit_operator("first").expect("the first turn runs");
    let was = h.prefix.clone();
    let id = h.prefix_id.clone();

    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();
    h.submit_operator("next").expect("the turn runs");

    assert!(
        reseat_rows(&h).is_empty(),
        "a note is not a reason to move the prompt: {:#?}",
        h.items()
    );
    assert!(warned(&h, "reseated").is_empty(), "nothing was re-seated");
    // The prefix record, byte for byte, and no new row in the store: this is the cache.
    assert_eq!(h.prefix, was, "the prompt moved, and it must not");
    assert_eq!(h.prefix_id, id, "no new prefix row was written");
    assert_eq!(
        crate::standing_notes::carried(&h.prefix.system),
        crate::standing_notes::carried(&was.system),
        "the section the model is reading is the one it opened with"
    );
    // The harness's own claim about the prompt it speaks is that same copy, not the live one.
    assert_eq!(
        h.config().system,
        h.prefix.system,
        "the live half must not claim a prompt the model is not sent"
    );
    // And what the provider was SENT: the same bytes on both rounds, one cold prefill and not two.
    let sent = sent.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(sent.len() >= 2, "two rounds: {sent:?}");
    assert_eq!(sent[0].0, sent[1].0, "the second round re-used the prefix");
    assert!(sent[1].1 > sent[0].1, "and carried the new row under it");

    // Nothing says the prompt moved, because it did not: the note is on disk and in the `notes`
    // tool's own answer, and the prompt folds it in where the prompt is rebuilt.
    assert!(
        notes_rows(&h).is_empty(),
        "a note the model was never given is not a prompt change: {:#?}",
        notes_rows(&h)
    );

    // Once, not once a turn.
    h.submit_operator("again").expect("the next turn runs");
    assert!(notes_rows(&h).is_empty(), "{:#?}", h.items());
}

/// The fold: the next base rebuild - a compaction, `/reseat`, a prune, a model switch - carries the
/// note into the prompt, and it is ONE re-seat, not a re-seat for the note and another for the
/// reason.
#[test]
fn the_next_base_rebuild_folds_the_note_in() {
    let dir = Scratch::new("note-fold");
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("first").expect("the first turn runs");
    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();
    h.submit_operator("next").expect("the turn runs");
    assert!(!h.prefix.system.contains("note-two"));

    // A note lives in the late tier; the compaction refreshes it there and the head stays.
    assert!(!h.late_system().contains("note-two"));
    h.compact().expect("the compaction runs");
    assert!(
        h.late_system().contains("note-two"),
        "the note is in the late tier now: {}",
        h.late_system()
    );
    assert_eq!(h.prefix.system, crate::config::head_system());
    assert!(reseat_rows(&h).is_empty(), "and no re-seat row was written");
    // A second turn has nothing further to say, and no row was ever written: the prompt carries it.
    h.submit_operator("after").expect("the turn runs");
    assert!(notes_rows(&h).is_empty(), "no row, folded once");
}

/// The change that must still re-seat, named: message 0's INSTRUCTIONS, outside the notes section.
/// A tail row cannot replace them - the model would be following two sets of rules at once, and the
/// prompt is the one place this tree puts a rule. The note that moved in the same breath rides that
/// fork, which is the fold, and there is no second re-seat.
#[test]
fn a_change_outside_the_notes_still_reseats_and_carries_them_in() {
    let dir = Scratch::new("note-and-rule");
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("first").expect("the first turn runs");
    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    h.submit_operator("next").expect("the turn runs");

    assert_eq!(reseat_rows(&h).len(), 1, "one re-seat: {:#?}", h.items());
    let said = warned(&h, "reseated");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("reseated: the system instructions changed."),
        "only the instructions moved; the note is late: {said:?}"
    );
    assert!(h.prefix.system.contains("A rule read live."));
    assert!(!h.prefix.system.contains("note-two"));
    assert!(
        h.late_system().contains("note-two"),
        "the note rode the fork in the late tier: {}",
        h.late_system()
    );
}

/// A session a person answers never re-seated on a note, and still does not: the card is about the
/// prompt's INSTRUCTIONS, and the note waits for a rebuild like everybody else's.
#[test]
fn a_changed_note_gives_an_operator_session_no_card_and_no_reseat() {
    let dir = Scratch::new("auto-reseat-note");
    let id = "s-operator-note";
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();
    let mut h = open(&dir, id, None);
    h.submit_operator("first").expect("the first turn runs");
    drop(h);
    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();
    let mut h = open(&dir, id, None);
    assert!(
        !h.config().system.contains("note-two"),
        "the note is not in the prompt the session speaks, nor in the one it claims"
    );
    assert_eq!(
        h.session_registry.stale_prefix(id),
        None,
        "a note is no card"
    );
    let was = h.prefix.clone();
    h.submit_operator("next").expect("the turn runs");
    assert!(reseat_rows(&h).is_empty());
    assert_eq!(h.prefix, was, "the operator's prompt is theirs to move");
    assert!(!h.prefix.system.contains("note-two"));
}

/// The `[meanwhile]` rows of the transcript, which is what the operator read twice.
fn meanwhile_rows(h: &Harness) -> Vec<String> {
    user_texts(h)
        .into_iter()
        .filter(|text| text.starts_with("[meanwhile] Finished"))
        .collect()
}

/// Every sentence this session said to itself - the rows a batch arrives as.
fn user_texts(h: &Harness) -> Vec<String> {
    h.items()
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::User { parts, .. } => parts.iter().find_map(|p| match p {
                UserPart::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect()
}

/// The take is where an ending stops being owed; the store's `delivered` is written once the row is
/// persisted, which is AFTER the fork a stale prompt reseats onto - and the fork re-arms from the
/// store, so without the take one batch would be delivered twice.
#[test]
fn a_batch_a_wake_has_taken_is_not_re_armed_by_the_fork_it_reseats_onto() {
    let dir = Scratch::new("auto-reseat-batch");
    let db = dir.0.join("sessions.db");
    let mut h = stale_session(&dir, QUEUE);
    let w = h.job_watchers().expect("a watcher set").clone();
    for (handle, slug) in [("j61", "first-end"), ("j62", "second-end")] {
        ended_in_the_store(&h, &db, QUEUE, handle, slug);
        w.hold(vec![done_job(QUEUE, handle, slug)]);
    }
    w.turn_ended(crate::jobwatch::TurnEnd::Done);

    assert!(
        h.wake().expect("the wake runs").is_some(),
        "the batch held through the last turn is a turn of its own"
    );
    assert_eq!(
        reseat_rows(&h).len(),
        1,
        "this test is about the fork, and the fork did not happen"
    );
    let said = meanwhile_rows(&h);
    assert_eq!(said.len(), 1, "one batch: {said:#?}");
    assert!(
        said[0].contains("j61") && said[0].contains("j62"),
        "{}",
        said[0]
    );

    // What the fork re-queued from the store, if anything, is the turn the ring would open.
    assert!(
        h.wake().expect("the second wake runs").is_none(),
        "the same batch was said twice: {:#?}",
        meanwhile_rows(&h)
    );
    assert_eq!(meanwhile_rows(&h).len(), 1, "one batch, once");

    // And an ending that arrives after the batch is still delivered: the mark is about what a door
    // has TAKEN, not a lid over the store.
    ended_in_the_store(&h, &db, QUEUE, "j63", "third-end");
    w.queue_for_test(done_job(QUEUE, "j63", "third-end"));
    assert!(
        h.wake().expect("the third wake runs").is_some(),
        "a new ending is owed and is said"
    );
    let all = user_texts(&h);
    assert!(
        all.iter().any(|t| t.contains("j63")),
        "the ending that arrived after the batch was not said: {all:#?}"
    );
    assert_eq!(
        all.iter().filter(|t| t.contains("j61")).count(),
        1,
        "the batch was said twice: {all:#?}"
    );
    assert_eq!(meanwhile_rows(&h).len(), 1, "one batch, once");
}

/// The operator's "reseat at the next compaction" choice is on the session row, hides the
/// card, waits through a turn, and is spent by the next fold for a provider door.
#[test]
fn a_reseat_at_compaction_choice_is_spent_by_the_next_fold_for_a_provider_door() {
    let dir = Scratch::new("reseat-at-compaction-provider");
    let id = "s-provider-reseat-at-compaction";
    let mut h = stale_session(&dir, id);
    let old = h.prefix.clone();
    h.set_reseat_at_compaction(true)
        .expect("the choice is recorded");
    assert!(h.reseat_at_compaction());
    let store =
        letibot_tokencore::store::Store::open(&dir.0.join("sessions.db")).expect("the store opens");
    assert!(
        store.reseat_at_compaction(id).unwrap(),
        "the choice is on the session row"
    );
    assert!(h.session_registry.reseat_at_compaction(id));
    assert!(
        h.session_registry.stale_prefix(id).is_none(),
        "the card is hidden while the choice stands"
    );
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    assert!(
        h.auto_reseat_before_turn(false).is_none(),
        "the pending choice waits for the fold"
    );
    h.compact().expect("the fold lands");
    assert_ne!(h.prefix, old, "the fold moved the prompt");
    assert!(
        h.prefix.system.contains("A rule read live."),
        "the new prefix is used after the fold"
    );
    assert!(!h.reseat_at_compaction(), "the fold spent the choice");
    assert!(!store.reseat_at_compaction(id).unwrap());
    assert!(!h.session_registry.reseat_at_compaction(id));
}
