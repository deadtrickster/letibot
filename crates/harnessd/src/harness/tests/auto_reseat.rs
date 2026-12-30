//! A session no person answers moves onto the current prompt before its turn; the operator's own
//! session keeps the card. A change to the standing notes does neither: the turn names it, and the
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

/// The session's tool schemas as the OTHER dialect renders them: a move in the SCHEMAS rather
/// than in the rules text. The half of the stale decision that still carries a live conversation,
/// because a schema is what the model can call, not what it is told.
fn schemas_moved(h: &mut Harness) {
    h.render = std::sync::Arc::new(crate::Dialect::Glm.wiring(None));
    let next = h
        .stale_candidate()
        .expect("the other dialect renders the schemas differently");
    assert_ne!(
        h.prefix.tools_json, next.tools_json,
        "this fixture has to move the SCHEMAS, not the rules"
    );
}

/// The rows a moved rules text arrived as: the tail row that tells the model what the new build's
/// rules say, instead of carrying the conversation onto the bytes that would cost a re-prefill.
fn prompt_rows(h: &Harness) -> Vec<String> {
    user_texts(h)
        .into_iter()
        .filter(|text| text.starts_with("[prompt] "))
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
fn the_queue_session_on_a_stale_prompt_keeps_its_bytes_and_waits_for_the_fold() {
    let dir = Scratch::new("auto-reseat-queue");
    let mut h = stale_session(&dir, QUEUE);
    let seated = h.prefix.clone();
    assert_eq!(h.config().on_stale(), crate::config::OnStale::Reseat);
    assert!(
        h.session_registry.stale_for_model(QUEUE).is_none(),
        "a session that reseats is not told the update is the person's"
    );
    h.submit_operator("review this").expect("the turn runs");
    // The prompt that moved is rules TEXT, and rules are guidance: the conversation keeps the
    // bytes it was seated with and the new wording waits for the fold. Carrying it cost a live
    // session 93k tokens on 2026-12-30 to land one reworded sentence.
    assert_eq!(h.prefix, seated, "the seated bytes stay in force");
    assert!(reseat_rows(&h).is_empty(), "{:#?}", h.items());
    assert!(warned(&h, "reseated").is_empty());
    let deferred = warned(&h, "rules_move_deferred");
    assert_eq!(deferred.len(), 1, "{deferred:?}");
    // The model is told what the new rules say, once, at the tail — before its own words.
    let said = prompt_rows(&h);
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].contains("lands at the next fold"), "{}", said[0]);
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
    assert!(
        last_user[n - 2].starts_with("[prompt] ") && last_user[n - 1] == "review this",
        "{last_user:#?}"
    );
    // The first turn's row came across with the conversation.
    assert!(last_user.iter().any(|t| t == "first"), "{last_user:?}");

    h.submit_operator("again").expect("the next turn runs");
    assert_eq!(prompt_rows(&h).len(), 1, "said once, not every turn");
    assert!(reseat_rows(&h).is_empty());

    // The fold is where the new bytes land: it rebuilds the prompt anyway, so nothing extra is
    // paid for the wait, and the row that said the change is not said again.
    h.compact().expect("the fold lands");
    assert_ne!(h.prefix, seated, "the fold adopted the build's prompt");
    assert_eq!(h.prefix.system, crate::config::head_system());
    assert!(reseat_rows(&h).is_empty(), "and no re-seat row was written");
    let told = prompt_rows(&h).len();
    h.submit_operator("after").expect("the turn runs");
    assert_eq!(
        prompt_rows(&h).len(),
        told,
        "adopted, so nothing further to say"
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
fn a_prompt_that_moves_while_the_session_runs_is_said_at_the_next_turn() {
    let dir = Scratch::new("auto-reseat-live");
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("one").expect("the first turn runs");
    assert!(reseat_rows(&h).is_empty(), "a fresh session is current");
    let seated = h.prefix.clone();
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    h.submit_operator("two").expect("the second turn runs");
    // Caught at the next turn — and said, not carried: the conversation keeps its bytes, the fold
    // takes the new ones, and the count of what a moved prefix would have cost is the row.
    assert_eq!(
        h.prefix, seated,
        "the move did not re-prefill the conversation"
    );
    assert_eq!(prompt_rows(&h).len(), 1, "{:#?}", h.items());
    assert!(
        prompt_rows(&h)[0].contains("A rule read live."),
        "the row says what the new rule is: {}",
        prompt_rows(&h)[0]
    );
    assert_eq!(warned(&h, "rules_move_deferred").len(), 1);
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
    // The new prompt cannot be recorded: its table is moved away under the harness. The move has
    // to be a SCHEMAS one: a rules rewording no longer reaches the store at all.
    let other = Store::open_private(&dir.0.join("sessions.db")).expect("a connection of its own");
    other
        .connection_of("stable_prefix")
        .execute_batch("ALTER TABLE stable_prefix RENAME TO stable_prefix_away")
        .expect("the table moves away");
    schemas_moved(&mut h);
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

/// The skill pins ride the late tier with the standing notes, and a reopened session keeps both the
/// fixed head and the late tier it was sent: the pin the box now names is said in the next turn.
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
        "the late tier already sent is not rewritten: {}",
        h.late_system()
    );
    h
}

/// The rows that name the pin.
fn pin_rows(h: &Harness) -> usize {
    user_texts(h)
        .iter()
        .filter(|t| t.contains("now: pinned `ghost-skill`"))
        .count()
}

#[test]
fn a_changed_skill_pin_is_said_once_and_the_first_turn_stays() {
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
        "and no file is said to have changed: {:#?}",
        h.items()
    );
    assert_eq!(pin_rows(&h), 1, "the turn names the pin: {:#?}", h.items());
    h.submit_operator("again").expect("the next turn runs");
    assert!(notes_rows(&h).is_empty(), "{:#?}", h.items());
    assert_eq!(pin_rows(&h), 1, "once: {:#?}", h.items());
    // A pin lives in the late tier, so the head never moves for it: no re-seat exists to take.
    assert!(
        h.reseat_target().expect("probing").is_none(),
        "a pin change moves nothing in the head"
    );
    assert!(!h.prefix.system.contains("`ghost-skill`"));
    assert!(!h.late_system().contains("`ghost-skill`"));
    h.compact().expect("the compaction runs");
    assert!(
        h.late_system().contains("`ghost-skill`"),
        "a fold composes the late tier anew: {}",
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
    assert_eq!(pin_rows(&h), 1, "{:#?}", h.items());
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

/// The rows that say a standing file moved.
fn notes_rows(h: &Harness) -> Vec<String> {
    user_texts(h)
        .into_iter()
        .filter(|t| t.contains("instruction file changed: AGENTS.md"))
        .collect()
}

/// A standing file changed mid-conversation is NOT a re-seat: message 0 and the late tier are the
/// bytes the session was seated with, re-read where a base rebuild happens (a compaction, a
/// re-seat). The change is named in the next turn, once.
#[test]
fn a_changed_note_never_moves_the_prompt_and_is_named_once() {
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

    // The change reaches the model as a line of the latest turn; its text is not sent.
    assert_eq!(notes_rows(&h).len(), 1, "{:#?}", h.items());
    assert!(!notes_rows(&h)[0].contains("note-two"));

    // Once, not once a turn.
    h.submit_operator("again").expect("the next turn runs");
    assert_eq!(notes_rows(&h).len(), 1, "{:#?}", h.items());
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
    // The turn after has nothing further to say: the prompt carries it now.
    let said = notes_rows(&h).len();
    h.submit_operator("after").expect("the turn runs");
    assert_eq!(notes_rows(&h).len(), said, "folded once, not said again");
}

/// The change that no longer carries a live conversation: message 0's INSTRUCTIONS, outside the
/// notes section. A rules rewording is guidance, so the tail says it and the fold lands it; the
/// conversation keeps the bytes its cached prefix is made of. The note that moved in the same
/// breath rides that same fold, which is where both of them belong.
#[test]
fn a_reworded_rule_and_a_changed_note_both_wait_for_the_fold() {
    let dir = Scratch::new("note-and-rule");
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("first").expect("the first turn runs");
    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();
    let seated = h.prefix.clone();
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    h.submit_operator("next").expect("the turn runs");

    assert!(
        reseat_rows(&h).is_empty(),
        "a rules rewording does not fork a live conversation: {:#?}",
        h.items()
    );
    assert!(warned(&h, "reseated").is_empty());
    assert_eq!(h.prefix, seated, "the turn was sent under the seated head");
    assert!(!h.prefix.system.contains("note-two"));
    assert_eq!(prompt_rows(&h).len(), 1, "the new rule is said at the tail");
    assert!(
        !h.late_system().contains("note-two"),
        "the note waits for a rebuild, as it always did"
    );

    h.compact().expect("the fold lands");
    assert!(
        h.prefix.system.contains("A rule read live."),
        "the fold is where the rule lands: {}",
        h.prefix.system
    );
    assert!(
        h.late_system().contains("note-two"),
        "the note rode the same fold in the late tier: {}",
        h.late_system()
    );
}

/// The change that must still re-seat, named: message 0's INSTRUCTIONS, outside the notes section.
/// A tail row cannot replace them - the model would be following two sets of rules at once, and the
/// prompt is the one place this tree puts a rule. Since `defer_rules_move` the instructions alone no
/// longer carry a live conversation, so this drives the same change through the SCHEMAS, which is
/// the move that still forks: the note moved in the same breath and rides that fork, which is the
/// fold, and there is no second re-seat.
#[test]
fn a_change_outside_the_notes_still_reseats_and_carries_them_in() {
    let dir = Scratch::new("note-and-rule");
    std::fs::write(dir.0.join("AGENTS.md"), "note-one: the first generation\n").unwrap();
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("first").expect("the first turn runs");
    std::fs::write(dir.0.join("AGENTS.md"), "note-two: a later generation\n").unwrap();
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    schemas_moved(&mut h);
    h.submit_operator("next").expect("the turn runs");

    assert_eq!(reseat_rows(&h).len(), 1, "one re-seat: {:#?}", h.items());
    let said = warned(&h, "reseated");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("the system instructions changed"),
        "{said:?}"
    );
    assert!(
        !said[0].contains("standing notes"),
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
    // The fork this test is about needs a move that still forks one: the schemas, not the rules.
    schemas_moved(&mut h);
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

/// The half of the stale decision that did NOT change: a schema is functional, so a live
/// conversation is carried onto it the turn it moves — a tool the model has never seen is one it
/// cannot call, and one that went away must stop being advertised. Rules wait for the fold; tools
/// do not, and a rules change that came with one rides the fork the schemas needed.
#[test]
fn a_moved_schema_still_carries_the_conversation_the_turn_it_moves() {
    let dir = Scratch::new("auto-reseat-schemas");
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("one").expect("the first turn runs");
    h.base_system = format!("{}\nA rule read live.", h.base_system);
    schemas_moved(&mut h);
    h.submit_operator("two").expect("the second turn runs");
    assert_eq!(reseat_rows(&h).len(), 1, "{:#?}", h.items());
    let said = warned(&h, "reseated");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        h.prefix.system.contains("A rule read live."),
        "the rules rode the fork the schemas needed"
    );
    assert!(
        prompt_rows(&h).is_empty(),
        "a conversation that really moved needs no tail row about its rules"
    );
    assert!(warned(&h, "rules_move_deferred").is_empty());
}

/// The head the last turn sent and the head this one sends are compared byte for byte, and where
/// they part is said ONCE — the offset, which part of the head, the bytes either side — as
/// `prefix_break`, which the metrics tap counts. This is the row that would have named the
/// 2026-12-30 break the turn it happened instead of leaving it as a slow turn.
#[test]
fn a_moved_prefix_is_counted_once_where_it_parted() {
    let dir = Scratch::new("prefix-break-live");
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("one").expect("the first turn runs");
    assert!(
        warned(&h, "prefix_break").is_empty(),
        "an unchanged prompt is not a break"
    );
    // Something re-read the tier that rides behind the head: a fork's `refresh_late_from_disk`, a
    // note accepted, a seat recomposed. Whatever made it, the bytes in front of the history are no
    // longer the bytes the server cached, and everything behind them is read again.
    h.set_late_system("the seat lines as this build composes them now".into());
    h.submit_operator("two").expect("the second turn runs");
    let said = warned(&h, "prefix_break");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("in the late tier"), "{said:?}");
    assert!(said[0].contains("byte "), "{said:?}");
    assert!(said[0].contains("the seat lines as this build"), "{said:?}");
    // The same bytes again are not a second break: one line per move, not one per turn.
    h.submit_operator("three").expect("the third turn runs");
    assert_eq!(
        warned(&h, "prefix_break").len(),
        1,
        "{:?}",
        warned(&h, "prefix_break")
    );
}

/// A conversation with rows and no recorded late tier is one whose bytes this build cannot know:
/// what it sends now is this build's composition, and everything behind it re-prefills. That was
/// the measured break — every session opened before the pin existed paid it on its first turn
/// after the update that wrote the pin — and there is nothing to compare the bytes with, so the
/// line names the reason instead of an offset.
#[test]
fn a_resumed_conversation_with_no_late_pin_says_its_prompt_moved() {
    let dir = Scratch::new("prefix-break-unpinned");
    let mut h = open(&dir, QUEUE, None);
    h.submit_operator("first").expect("the first turn runs");
    let transcript = h.transcript_id.clone();
    drop(h);
    // The conversation predates the pin: wipe the row this build wrote for it.
    let store = Store::open(&dir.0.join("sessions.db")).expect("the store opens");
    store
        .connection_of("transcript")
        .execute_batch(&format!(
            "UPDATE transcript SET late_pin = NULL WHERE id = '{transcript}'"
        ))
        .expect("the pin goes away");
    drop(store);
    let mut h = open(&dir, QUEUE, None);
    assert!(
        warned(&h, "prefix_break").is_empty(),
        "said on the turn that sends the bytes, not at the open that decided them"
    );
    h.submit_operator("second").expect("the turn runs");
    let said = warned(&h, "prefix_break");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("no recorded late tier"), "{said:?}");
    h.submit_operator("third").expect("the next turn runs");
    assert_eq!(warned(&h, "prefix_break").len(), 1, "once, not every turn");
}

/// The invariant, stated as bytes. A session opened on build N-1's prompt keeps those bytes across
/// the restart onto build N, and the first turn it sends begins with them; the new wording arrives
/// at the tail and lands at the fold. The fixture is a recorded prompt — the tier a live session
/// was caught with, written back the way the daemon writes it — and the change is the class that
/// broke it on 2026-12-30: one line of rules reworded, which cost 93k tokens of re-prefill on a
/// live DeepSeek session for one sentence about a worktree branch.
#[test]
fn a_session_opened_on_the_previous_builds_prompt_keeps_its_bytes_across_the_restart() {
    let dir = Scratch::new("prefix-frozen-across-update");
    let id = "s-frozen-across-update";
    let mut h = open(&dir, id, None);
    h.submit_operator("first").expect("the first turn runs");
    let now = h.late_system().to_string();
    assert!(!now.is_empty(), "the seat composes a tier to be recorded");
    // Build N-1's bytes: the same tier with one line reworded. Which line does not matter to the
    // invariant — that a live session keeps whatever it was sent under is the whole rule.
    let then = {
        let mut lines: Vec<String> = now.lines().map(str::to_string).collect();
        let first = lines.first_mut().expect("a tier with a line in it");
        *first = format!("{first}, as the previous build worded it");
        lines.join("\n")
    };
    assert_ne!(now, then);
    // Recorded the way the daemon records it, so a resume reads the fixture through the real path.
    h.set_late_system(then.clone());
    h.pin_late();
    drop(h);

    let (mut h, sent) = open_recording(&dir, id);
    h.submit_operator("second")
        .expect("the turn after the update runs");
    assert_eq!(
        h.late_system(),
        then,
        "a resumed session sends the bytes it was seated with, not this build's composition"
    );
    let rounds = sent.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert_eq!(rounds.len(), 1, "{rounds:#?}");
    assert!(
        rounds[0].0.contains(&then),
        "the prompt on the wire is the recorded one, from its first byte to its last"
    );
    assert!(
        !rounds[0].0.contains(&now),
        "and not this build's reworded line"
    );
    assert!(
        reseat_rows(&h).is_empty(),
        "nothing carried the conversation anywhere"
    );
    assert!(
        warned(&h, "prefix_break").is_empty(),
        "and nothing moved to be counted"
    );
}
