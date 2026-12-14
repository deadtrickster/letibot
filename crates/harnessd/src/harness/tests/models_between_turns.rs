//! A `/models NAME` typed while NO turn runs. It is the switch it has always been: made where it
//! is read, with the reply saying when it takes, and nobody asked. The "when" card is a TURN's
//! question - a call in flight is what makes two moments differ - and between turns it only put
//! the switch behind a person: a seat's `leticode_model` was answered `ok: true` for a model the
//! next turn did not run on.
//!
//! What a card posed DURING a turn leaves behind is read here too: the door its answer comes back
//! through when the turn ended first (`Harness::the_asked_switch_between_turns`). The answer is
//! written into the ask's cell by hand, as the card's own unit tests do, so the door is judged with
//! no thread and no person in it.

use super::*;
use crate::harness::switch_ask::Asked;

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

/// The session with a head sitting where a card would be answered, so a door that posed one could
/// not be silent for want of a person.
fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    let hub = Hub::new(cfg.session_id.clone());
    let _head = hub.attach(
        "tui",
        "operator",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    Harness::open(&parts, cfg.clone(), hub).expect("the session opens")
}

/// A session deepseek's, with the model it is on noted.
fn on_deepseek(cfg: &Config) -> Harness {
    let mut h = open(cfg);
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

/// A plain line between turns is made where it is read, with no question and no wait - and the
/// reply says when it takes, which is the sentence a seat's `leticode_model` reports as its answer.
#[test]
fn a_plain_line_between_turns_is_made_at_once_with_no_card() {
    let (dir, cfg) = scratch("plain");
    let mut h = on_deepseek(&cfg);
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
    let mut h = on_deepseek(&cfg);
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
    let mut h = on_deepseek(&cfg);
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
    let mut h = on_deepseek(&cfg);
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
    let mut h = on_deepseek(&cfg);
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
    let mut h = on_deepseek(&cfg);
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
