//! A `/models NAME` typed while NO turn runs was the one switch nobody was asked about: the next
//! turn pays for a cold cache at the new door, and the next fold asks a smaller question. These
//! drive the door that poses the card (`Harness::ask_when_between_turns`), the door its answer comes
//! back through (`Harness::the_asked_switch_between_turns`), and the two lines that ask nothing.
//!
//! The answer is written into the ask's cell by hand, as the card's own unit tests do, so the door
//! is judged with no thread and no person in it. The card's ROWS are pinned in
//! `switch_ask.rs`, next to the code that builds them.

use super::*;
use crate::harness::switch_ask::{Asked, BetweenTurns};

/// Providers of this test's own on a port nothing listens on: a switch is built and recorded here,
/// never called.
fn scratch(tag: &str) -> (std::path::PathBuf, Config) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("between-turns-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [glm]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = "s-between-turns".into();
    at_always_ask(&mut cfg);
    cfg.web_search = None;
    cfg.providers_file = Some(file);
    (dir, cfg)
}

fn on(name: &str, model: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(model.into()),
        api_key: None,
        thinking: false,
    }
}

/// The session with a head sitting where a card would be answered: the door asks this question only
/// when somebody is at the seat to hear it.
fn open(cfg: &Config, with_head: bool) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    let hub = Hub::new(cfg.session_id.clone());
    if with_head {
        let _head = hub.attach(
            "tui",
            "operator",
            letibot_sessionlog::protocol::Caps::default(),
            0,
        );
    }
    Harness::open(&parts, cfg.clone(), hub).expect("the session opens")
}

/// A session deepseek's, with the model it is on noted.
fn on_deepseek(cfg: &Config, with_head: bool) -> Harness {
    let mut h = open(cfg, with_head);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    h
}

fn warnings(h: &Harness, code: &str) -> Vec<String> {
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

/// The line the answer chose, written where `the_ask` would leave it.
fn answered(h: &mut Harness, when: crate::harness::SwitchWhen) {
    *h.switch_ask.cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(Asked::Answered {
        choice: Some(on("glm", "glm-4.6")),
        target: "glm/glm-4.6".into(),
        when,
        by: "dead".into(),
        subagents: false,
    });
}

/// A plain line with a head at the seat is a question, and the line is answered with the words that
/// say so rather than with the switch.
#[test]
fn a_plain_line_between_turns_poses_the_card() {
    let (dir, cfg) = scratch("poses");
    let h = on_deepseek(&cfg, true);
    match h.ask_when_between_turns("models glm/glm-4.6", true) {
        BetweenTurns::Asked(said) => {
            assert!(
                said.contains("glm/glm-4.6") && said.contains("when it should take"),
                "the ack says a card is asking: {said}"
            );
        }
        other => panic!("a plain line with a head at the seat asked nothing: {other:?}"),
    }
    // The line's own act is the card's answer, not this door's: nothing has moved yet.
    assert_eq!(h.model_name(), "deepseek/deepseek-flash");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The lines that ask nothing: the children's scope, a line the door cannot carry, a seat nobody is
/// at, and a switch already waiting. Each is `Plain`, which is the caller's instruction to switch
/// the line exactly as it did before the card existed.
#[test]
fn the_lines_that_ask_nothing_are_answered_as_they_were() {
    let (dir, cfg) = scratch("plain");
    let mut h = on_deepseek(&cfg, true);
    for line in [
        "models glm/glm-4.6 --subagents",
        "models nosuchdoor/model",
        "models glm/glm-4.6 on-compaction",
    ] {
        assert_eq!(
            h.ask_when_between_turns(line, true),
            BetweenTurns::Plain,
            "{line} is not this conversation's card"
        );
    }
    // A second question would replace the switch already waiting, so the door asks nothing while one is.
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    let said = h
        .set_provider(Some(on("glm", "glm-4.6")))
        .expect("the switch waits for the turn's end");
    assert!(said.contains("when this turn ends"), "{said}");
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    assert_eq!(
        h.ask_when_between_turns("models glm/glm-4.6", true),
        BetweenTurns::Plain,
        "a switch is already waiting for its moment"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A session with nobody at a head is not asked: the card would be a line that stopped working.
#[test]
fn a_session_with_no_head_is_switched_and_not_asked() {
    let (dir, cfg) = scratch("no-head");
    let h = on_deepseek(&cfg, false);
    assert_eq!(
        h.ask_when_between_turns("models glm/glm-4.6", true),
        BetweenTurns::Plain,
        "with no head to answer, the line is the plain switch it always was"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A program's line is answered as the switch it is, even with a person at the seat: the card asks
/// a person WHEN, and a program that sends `/models` has already said when (now). The door's own
/// reading of who sent it is the caller's ([`super::Harness::ask_when_between_turns`]'s
/// `from_a_person`), because only the door holds the author.
#[test]
fn a_programs_line_is_switched_and_not_asked() {
    let (dir, cfg) = scratch("a-program");
    let h = on_deepseek(&cfg, true);
    assert_eq!(
        h.ask_when_between_turns("models glm/glm-4.6", false),
        BetweenTurns::Plain,
        "a bridge's `leticode_model` was put to a person as a question"
    );
    // And the same line from a person IS the question: the gate is the sender and not the line.
    assert!(
        matches!(
            h.ask_when_between_turns("models glm/glm-4.6", true),
            BetweenTurns::Asked(_)
        ),
        "a person's own line is the question this door exists to ask"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A plain line taken at the RAW door - the one a program's line and a card's own answer go through -
/// is made where it is read, with no question and no wait, and the reply says when it takes. This is
/// the sentence a seat's `leticode_model` reports, and what `ask_when_between_turns` answers `Plain`
/// for.
#[test]
fn a_plain_line_between_turns_is_made_at_once_with_no_card() {
    let (dir, cfg) = scratch("raw-door");
    let mut h = on_deepseek(&cfg, true);
    let reply = h.apply_a_models_line("models glm/glm-4.6");
    assert!(reply.ok, "the line was answered: {:?}", reply.lines);
    let said = reply.lines.join("\n");
    assert!(
        said.contains("turns go to glm/glm-4.6 from the next one on"),
        "the reply says when the switch takes effect: {said}"
    );
    assert_eq!(h.model_name(), "glm/glm-4.6", "the switch was made");
    assert!(h.pending_switch.is_none(), "nothing is left waiting");
    assert!(
        !h.hub
            .retained()
            .iter()
            .any(|e| matches!(&e.event, SessionEvent::DecisionRequested { .. })),
        "a card was posed between turns: {:?}",
        warnings(&h, "slash")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A moment word on the line is still a wait - a fold is not a turn - so this is the one line
/// between turns that does not move the session.
#[test]
fn the_folds_word_is_still_a_wait_between_turns() {
    let (dir, cfg) = scratch("fold-word");
    let mut h = on_deepseek(&cfg, true);
    let reply = h.apply_a_models_line("models glm/glm-4.6 on-compaction");
    assert!(reply.ok, "the line was answered: {:?}", reply.lines);
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "the fold has not come, so the model has not moved"
    );
    assert_eq!(
        h.pending_switch.as_ref().map(|p| p.when),
        Some(crate::harness::SwitchWhen::OnCompaction),
        "the switch stands for the next fold"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fold's row, answered after the turn it was posed in had ended: every other moment is made at
/// once between turns, but a fold is not a turn, so the switch stands and says so in the pending
/// line's own words.
#[test]
fn a_fold_answer_between_turns_pends_the_switch() {
    let (dir, cfg) = scratch("fold-row");
    let mut h = on_deepseek(&cfg, true);
    answered(&mut h, crate::harness::SwitchWhen::OnCompaction);
    h.the_asked_switch_between_turns();
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "the fold has not come, so the model has not moved"
    );
    assert_eq!(
        h.pending_switch.as_ref().map(|p| p.when),
        Some(crate::harness::SwitchWhen::OnCompaction),
        "the switch stands for the next fold"
    );
    let said = warnings(&h, "model_switch_pending");
    assert!(
        said.iter()
            .any(|s| s.contains("glm/glm-4.6") && s.contains("compacts")),
        "the wait is said: {said:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A card's first row answered after its turn ended: with no turn in flight the next turn IS now,
/// so the switch is made where it was chosen and nothing waits.
#[test]
fn a_next_turn_answer_between_turns_is_made_at_once() {
    let (dir, cfg) = scratch("next-turn");
    let mut h = on_deepseek(&cfg, true);
    answered(&mut h, crate::harness::SwitchWhen::TurnEnd);
    h.the_asked_switch_between_turns();
    assert_eq!(
        h.model_name(),
        "glm/glm-4.6",
        "the next turn is the new door's"
    );
    assert!(h.pending_switch.is_none(), "nothing is left waiting");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The card's cancel: the switch is not made, not pended, and the session stays where it was. The
/// door is the one the head's answer reaches, and it is the same act `models cancel` performs.
#[test]
fn the_cancel_row_makes_no_switch() {
    let (dir, cfg) = scratch("cancel-row");
    let mut h = on_deepseek(&cfg, true);
    // A switch waiting for the turn's end, called off by the card's cancel.
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.set_provider(Some(on("glm", "glm-4.6")))
        .expect("the switch waits");
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    assert!(h.pending_switch.is_some(), "it waits before the cancel");
    *h.switch_ask.cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(Asked::Cancelled {
        target: "glm/glm-4.6".into(),
        by: "dead".into(),
    });
    h.the_asked_switch_between_turns();
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "the cancel makes no switch at all"
    );
    assert!(h.pending_switch.is_none(), "and nothing is left waiting");
    let said = warnings(&h, "model_switch_pending");
    assert!(
        said.iter().any(|s| s.contains("called off")),
        "the called-off switch is said: {said:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `models cancel`, the status row's two words, at the daemon's door: it calls off what waits, says
/// so once, and a second `cancel` says there was nothing to call off rather than pretending.
#[test]
fn models_cancel_calls_off_the_waiting_switch_once() {
    let (dir, cfg) = scratch("cancel-verb");
    let mut h = on_deepseek(&cfg, true);
    assert_eq!(
        h.call_off_the_pending_switch("the status row's `cancel` was clicked"),
        None,
        "nothing waits yet"
    );
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.set_provider(Some(on("glm", "glm-4.6")))
        .expect("the switch waits");
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    let said = h
        .call_off_the_pending_switch("the status row's `cancel` was clicked")
        .expect("the waiting switch is called off");
    assert!(
        said.contains("glm/glm-4.6") && said.contains("turns stay on deepseek/deepseek-flash"),
        "{said}"
    );
    assert!(h.pending_switch.is_none());
    assert_eq!(
        h.call_off_the_pending_switch("the status row's `cancel` was clicked"),
        None,
        "a second cancel has nothing to call off"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The number on the card's first row is THIS conversation's count, read through the door the wall
/// judges with (`note_switch_facts` → `Harness::wall_count`) and not a hand-built fact: the ledger
/// is the only thing that says how big the next turn's cold request is, and a row priced from
/// anything else prices the wrong choice. Waiting for the card on the hub is also the proof the
/// door POSED it - the ack alone only says the question thread started.
#[test]
fn the_cold_row_prices_this_sessions_own_ledger() {
    let (dir, cfg) = scratch("cold-count");
    let mut h = on_deepseek(&cfg, true);
    h.session.ledger =
        letibot_tokencore::ledger::TokenLedger::new("s-between-turns", &[7u32; 40_000])
            .expect("a ledger of a known size");
    let want = crate::context_claim::grouped(h.wall_count(h.session.ledger.len() as u64));
    match h.ask_when_between_turns("models glm/glm-4.6", true) {
        BetweenTurns::Asked(_) => {}
        other => panic!("a plain line with a head at the seat asked nothing: {other:?}"),
    }
    let mut rows: Option<Vec<String>> = None;
    for _ in 0..400 {
        // The card THIS door posed, picked by the door it names: a hub carries other cards' rows
        // too, and the assertion is about this one.
        if let Some(r) = h.hub.retained().iter().find_map(|e| match &e.event {
            // A QUESTION rides the event's `choices`, not its `options` (`answers::pose_question`).
            SessionEvent::DecisionRequested {
                summary, choices, ..
            } if summary.contains("glm/glm-4.6") => Some(choices.clone()),
            _ => None,
        }) {
            rows = Some(r);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let rows = rows.expect("the switch card reached the hub the head reads");
    assert!(
        rows.first().is_some_and(|r| r.contains(&want)),
        "the cold row's number is not the session's own count ({want}): {rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
