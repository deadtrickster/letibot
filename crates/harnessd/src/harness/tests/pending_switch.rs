//! A `/models` typed mid-turn is a `model_switch` intent in the store: a daemon that dies before the
//! turn ends leaves it for the next one, which draws the pending line again from the store, applies
//! the switch at the next turn's start, and lets a later `/models` replace it, naming it.

use super::*;
use letibot_tokencore::store::IntentKind;

/// A store of this test's own, and the providers a switch names: nothing listens on the port, and
/// nothing here makes a model call.
fn scratch(tag: &str) -> (std::path::PathBuf, std::path::PathBuf, Config) {
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("pending-switch-{tag}-{}", std::process::id()));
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
    cfg.session_id = "s-pending-switch".into();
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

/// The store's `model_switch` rows for the session, as (open, delivered, closed-with-a-note).
fn switches(store: &std::path::Path, session: &str) -> (usize, usize, Vec<String>) {
    let store = letibot_tokencore::Store::open(store).expect("the store opens");
    let open = store
        .open_intents(session, IntentKind::ModelSwitch)
        .unwrap()
        .len();
    let all = store.intents_of(session).unwrap();
    let delivered = all.iter().filter(|i| i.delivered()).count();
    let notes = all
        .iter()
        .filter(|i| i.closed_ms.is_some() && !i.note.is_empty())
        .map(|i| i.note.clone())
        .collect();
    (open, delivered, notes)
}

/// Daemon one: a session on deepseek, a turn in flight, `/models glm` - and the daemon dies with
/// the turn (dropped, so no clock ever ends and nothing is applied).
fn a_daemon_that_died_with_a_switch_pending(cfg: &Config) {
    let mut one = open(cfg);
    one.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    // The worker's half of a `/models` between turns: the row a restart resumes on.
    one.persist_provider_choice()
        .expect("the row follows the switch");
    one.prompt_in_flight.store(true, Ordering::SeqCst);
    let said = one
        .set_provider(Some(on("glm", "glm-4.6")))
        .expect("the switch is taken");
    assert!(said.contains("when this turn ends"), "{said}");
    let (open, delivered, _) = switches(&cfg.store.clone().unwrap(), &cfg.session_id);
    assert_eq!((open, delivered), (1, 0), "kept, open, before the death");
    drop(one);
}

/// The restart: the pending line is drawn from the store, nothing is applied at the open, and a
/// `/models Y` before the boundary replaces the waiting switch and names it.
#[test]
fn a_switch_that_waited_across_a_restart_is_drawn_from_the_store_and_replaced_by_name() {
    let (dir, store, cfg) = scratch("replace");
    a_daemon_that_died_with_a_switch_pending(&cfg);

    let mut two = open(&cfg);
    two.restore_provider_choice();
    two.restore_pending_switch();
    assert_eq!(
        two.model_name(),
        "deepseek/deepseek-flash",
        "the model the row holds, and not the switch: nothing is applied at the open"
    );
    let said = warnings(&two, "model_switch_pending");
    assert!(
        said.iter()
            .any(|s| s.contains("glm/glm-4.6") && s.contains("restarted")),
        "the pending line, from the store: {said:?}"
    );

    // `/models grok` before the boundary: nothing is in flight, so it applies now, and the switch
    // that waited is replaced - named, in the sentence and in the store.
    let said = two
        .set_provider(Some(on("grok", "grok-4")))
        .expect("the switch applies between turns");
    assert!(
        said.contains("The pending switch to glm/glm-4.6 is replaced by this one"),
        "{said}"
    );
    assert_eq!(two.model_name(), "grok/grok-4");
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!(
        (open, delivered),
        (0, 0),
        "the waiting switch is closed, not delivered"
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("replaced by the switch to grok/grok-4, made between turns")),
        "{notes:?}"
    );
    assert!(two.pending_switch.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The restart, with no later `/models`: the next turn runs on the waiting switch's model, the
/// intent is delivered by that apply, and the turn after that applies nothing again.
#[test]
fn a_switch_that_waited_across_a_restart_runs_the_next_turn_on_it_once() {
    let (dir, store, cfg) = scratch("apply");
    a_daemon_that_died_with_a_switch_pending(&cfg);

    let mut two = open(&cfg);
    two.restore_provider_choice();
    two.restore_pending_switch();
    assert!(two.pending_switch.is_some(), "it waits for the next turn");

    // The next turn: the switch applies at its start, so the turn's own door sees the new model.
    let mut seen = Vec::new();
    crate::turn_tail::run_turn(
        &mut two,
        &mut crate::turn_tail::Bare,
        crate::turn_tail::Door::Prompt,
        |h| {
            seen.push(h.model_name());
            Ok(None)
        },
    );
    assert_eq!(
        seen,
        vec!["glm/glm-4.6"],
        "the turn ran on the switch's model"
    );
    assert!(two.pending_switch.is_none(), "applied, not carried on");
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!(
        (open, delivered),
        (0, 1),
        "delivered by the apply: {notes:?}"
    );
    assert!(notes.is_empty(), "and nothing says otherwise: {notes:?}");
    assert_eq!(
        warnings(&two, "model_switch_applied")
            .iter()
            .filter(|s| s.contains("waited across the restart stands"))
            .count(),
        1
    );
    // The session row follows the apply, so a SECOND restart resumes on it.
    two.persist_provider_choice().expect("the row follows");
    let store = letibot_tokencore::Store::open(&store).unwrap();
    assert_eq!(
        store.provider_choice(&cfg.session_id).unwrap(),
        Some("glm/glm-4.6".into())
    );

    // The turn after that: nothing is applied again.
    crate::turn_tail::run_turn(
        &mut two,
        &mut crate::turn_tail::Bare,
        crate::turn_tail::Door::Prompt,
        |h| {
            assert_eq!(h.model_name(), "glm/glm-4.6");
            Ok(None)
        },
    );
    assert_eq!(warnings(&two, "model_switch_applied").len(), 1, "said once");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The restart through the door a daemon opens with: `Sessions::open_first` (what `--session` and
/// `--continue` run) restores the model from the row and then the switch from the store - nothing
/// applied, the pending line on the hub from the store, and the row still open for the next turn.
#[test]
fn the_daemons_open_brings_back_the_switch_that_waited() {
    let (dir, store, mut cfg) = scratch("open-first");
    a_daemon_that_died_with_a_switch_pending(&cfg);
    cfg.permission = Vec::new();
    cfg.http_retries = 0;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(cfg.session_id.clone(), "", crate::Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let mut sessions = crate::Sessions::open_first(&parts, cfg.clone(), registry.clone())
        .expect("the session opens");
    let h = sessions
        .harness_of(&cfg.session_id)
        .expect("the daemon holds it open");
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "the model the row holds, and not the switch: nothing is applied at the open"
    );
    assert!(
        h.pending_switch.is_some(),
        "the switch that waited across the restart is the one waiting now"
    );
    let said = warnings(h, "model_switch_pending");
    assert!(
        said.iter()
            .any(|s| s.contains("glm/glm-4.6") && s.contains("restarted")),
        "the pending line, drawn from the store at the open: {said:?}"
    );
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!(
        (open, delivered),
        (1, 0),
        "still open: the next turn's start delivers it, not the open: {notes:?}"
    );
    drop(sessions);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A second `/models` while the first still waits replaces it in the store too: the group has one
/// open row, and the one it replaced is closed naming its replacement.
#[test]
fn a_later_switch_replaces_the_pending_one_in_the_store_and_names_it() {
    let (dir, store, cfg) = scratch("replace-live");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.set_provider(Some(on("glm", "glm-4.6")))
        .expect("the first switch waits");
    let said = h
        .set_provider(Some(on("grok", "grok-4")))
        .expect("the second waits too");
    assert!(
        said.contains("It replaces the pending switch to glm/glm-4.6"),
        "{said}"
    );
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!((open, delivered), (1, 0), "one open row: last wins");
    assert!(
        notes.iter().any(|n| n.starts_with("replaced by #")),
        "{notes:?}"
    );
    // Choosing the model already on calls the waiting switch off, in the store too.
    let said = h
        .set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the call-off is taken");
    assert!(said.contains("called off"), "{said}");
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!((open, delivered), (0, 0));
    assert!(
        notes
            .iter()
            .any(|n| n.contains("called off: the model already on was chosen")),
        "{notes:?}"
    );
    h.prompt_in_flight.store(false, Ordering::SeqCst);
    let _ = std::fs::remove_dir_all(&dir);
}
