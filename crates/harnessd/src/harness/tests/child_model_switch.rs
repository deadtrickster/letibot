//! R500: a model pick aimed at a CHILD session gets an ack on the picking head, and the switch is
//! recorded where the moment it names comes. The defect these pin is the mid-turn `when` door: an
//! `Ask` line used to be consumed by the steering poll, which posed a card and dropped the moment, so
//! a `when` pick mid-turn was recorded nowhere and applied nowhere.
//!
//! Each test drives [`Harness::apply_queued_model`] directly - the ONE door with `&mut self` that can
//! pend - by queueing the line a head types and calling it, and asserts on the SYNCHRONOUS effects:
//! the `model_switch_pending` / `model_switch_applied` / `slash_refused` warning, the pending
//! switch's moment, and the store's `model_switch` row. The `ask_when` card is posed on its own
//! thread and never answered here, so nothing is asserted on it.

use super::*;
use letibot_tokencore::store::IntentKind;

/// A store and providers of this test's own: nothing listens on the port, and no model call is made.
fn scratch(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, Config) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("child-model-switch-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch directory");
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [glm]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [grok]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .unwrap();
    let mut cfg = Config::for_this_box(&dir);
    cfg.session_id = "s-child-model-switch".into();
    at_always_ask(&mut cfg);
    cfg.web_search = None;
    cfg.providers_file = Some(file);
    cfg.store = Some(dir.join("sessions.db"));
    let store = cfg.store.clone().unwrap();
    (dir, store, cfg)
}

fn open(cfg: &Config) -> Harness {
    let parts = Parts::load(cfg).expect("the byte vocabulary needs no file");
    Harness::open(&parts, cfg.clone(), Hub::new(cfg.session_id.clone())).expect("the session opens")
}

fn on(name: &str, model: &str) -> crate::config::ProviderConfig {
    crate::config::ProviderConfig {
        name: name.into(),
        model: Some(model.into()),
        api_key: None,
        thinking: false,
    }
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

/// The store's `model_switch` rows for the session, as (open, delivered).
fn switches(store: &std::path::Path, session: &str) -> (usize, usize) {
    let store = letibot_tokencore::Store::open(store).expect("the store opens");
    let open = store
        .open_intents(session, IntentKind::ModelSwitch)
        .unwrap()
        .len();
    let all = store.intents_of(session).unwrap();
    let delivered = all.iter().filter(|i| i.delivered()).count();
    (open, delivered)
}

/// Queue the line a head types at a session with a turn in flight, then run the mid-turn door. The
/// line is queued the way `set_model` and a head's own pick queue it: a `Slash` command on the hub.
fn pick_mid_turn(h: &mut Harness, line: &str) -> bool {
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.hub.submit_daemon(
        format!("agent:{}", h.cfg.session_id),
        "leticode_model",
        letibot_sessionlog::hub::CommandKind::Slash {
            line: line.to_string(),
        },
    );
    h.apply_queued_model()
}

/// Test 1: a `when` pick mid-turn is RECORDED, not dropped. The ack says the switch waits for the
/// turn's end, the pending switch stands at `TurnEnd`, and the store holds the `model_switch` row.
/// RED before the fix: the steering-poll door consumed the `Ask` line and posed a card, so nothing
/// was recorded and `apply_queued_model` returned false with no pending switch.
#[test]
fn a_child_when_pick_mid_turn_is_recorded_for_the_turns_end() {
    let (dir, store, cfg) = scratch("when-recorded");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");

    pick_mid_turn(&mut h, "models glm/glm-4.6 when");

    assert_eq!(
        h.pending_switch.as_ref().map(|p| p.when),
        Some(crate::harness::models::SwitchWhen::TurnEnd),
        "THE DEFECT: a `when` pick mid-turn was recorded nowhere"
    );
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "not applied mid-turn"
    );
    let said = warnings(&h, "model_switch_pending");
    assert!(
        said.iter()
            .any(|s| s.contains("glm/glm-4.6") && s.contains("when this turn ends")),
        "the recorded switch is said in the pending line's words: {said:?}"
    );
    let (open, delivered) = switches(&store, &cfg.session_id);
    assert_eq!((open, delivered), (1, 0), "kept, open, at the turn's end");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 2: an idle child's pick APPLIES. No turn is in flight, so the door takes the line and the
/// model moves at once - the ack is the applied line, not a pending one.
#[test]
fn a_child_idle_pick_applies_at_once() {
    let (dir, _store, cfg) = scratch("idle-applies");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    // No turn in flight: the plain door applies between turns.
    let said = h
        .set_provider(Some(on("glm", "glm-4.6")))
        .expect("the switch applies between turns");
    assert!(said.contains("glm/glm-4.6"), "{said}");
    assert_eq!(
        h.model_name(),
        "glm/glm-4.6",
        "the idle child moved at once"
    );
    assert!(
        h.pending_switch.is_none(),
        "nothing waits when nothing was in flight"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 3: an unknown model is REFUSED, with no card and no pending switch. The line is answered at
/// the mid-turn door with the `slash_refused` warning, and the session stays where it was.
#[test]
fn a_child_unknown_model_pick_is_refused_not_asked() {
    let (dir, store, cfg) = scratch("unknown-refused");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");

    pick_mid_turn(&mut h, "models no-such-door-at-all when");

    assert!(
        h.pending_switch.is_none(),
        "a refused name was still recorded as a switch"
    );
    assert_eq!(h.model_name(), "deepseek/deepseek-flash");
    let refused = warnings(&h, "slash_refused");
    assert!(
        !refused.is_empty(),
        "the refusal was not said at the mid-turn door: {:?}",
        warnings(&h, "model_switch_not_asked")
    );
    let (open, delivered) = switches(&store, &cfg.session_id);
    assert_eq!((open, delivered), (0, 0), "a refused name wrote no row");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 4: a `now` pick mid-turn is recorded for the round boundary and said as the pending line's
/// own words; the call in flight is cancelled and the round asked again there. `apply_queued_model`
/// says `made` - the switch stands at once, for the moment `now` names.
#[test]
fn a_child_now_pick_mid_turn_stands_at_the_round_boundary() {
    let (dir, _store, cfg) = scratch("now-stands");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");

    let made = pick_mid_turn(&mut h, "models glm/glm-4.6 now");

    assert!(made, "a `now` pick stands at once, for the round boundary");
    let said = warnings(&h, "model_switch_pending");
    assert!(
        said.iter()
            .any(|s| s.contains("glm/glm-4.6") && s.contains("cancelled")),
        "the `now` switch is said as the pending line's words: {said:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Test 5: a `turn-end` pick mid-turn is acked as recorded and applies at the turn's end. `turn-end`
/// is the DEFAULT moment and carries no word, so the line is the plain `/models NAME`; read under a
/// turn in flight it pends at `TurnEnd`, and the turn's end is where it lands.
#[test]
fn a_child_turn_end_pick_is_recorded_and_applies_at_the_end() {
    let (dir, store, cfg) = scratch("turn-end");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");

    // `turn-end` is the default, so the line carries no word: the plain switch.
    pick_mid_turn(&mut h, "models glm/glm-4.6");

    assert_eq!(
        h.pending_switch.as_ref().map(|p| p.when),
        Some(crate::harness::models::SwitchWhen::TurnEnd),
        "the moment recorded is the turn's end"
    );
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "not applied mid-turn"
    );
    let (open, delivered) = switches(&store, &cfg.session_id);
    assert_eq!((open, delivered), (1, 0), "kept, open, at the turn's end");

    // The turn's end is where it stands.
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    h.apply_pending_switch();
    assert_eq!(
        h.model_name(),
        "glm/glm-4.6",
        "and it did not wait past the turn it was told to wait out"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
