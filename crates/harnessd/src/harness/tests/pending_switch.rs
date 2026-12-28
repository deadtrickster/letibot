//! A `/models` typed mid-turn is a `model_switch` intent in the store: a daemon that dies before the
//! turn ends leaves it for the next one, which draws the pending line again from the store, applies
//! the switch at the next turn's start, and lets a later `/models` replace it, naming it.
//! A switch whose moment is a FOLD is the same row with a moment no turn takes: only `compact_with`'s
//! door applies it, and a restart brings it back still waiting for that fold.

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
    let sessions = crate::Sessions::open_first(&parts, cfg.clone(), registry.clone())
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

/// A switch whose moment is a fold: no turn takes it, and the fold's door does, said once. The
/// summary is written by the model the session is on and the round after the fork is the new one's.
#[test]
fn a_switch_whose_moment_is_a_fold_is_applied_by_the_fold_and_by_no_turn() {
    let (dir, store, cfg) = scratch("fold");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    // The typed line, through the one door every `/models …` goes through. Nothing is in flight, and
    // this moment is still held: a fold is not a turn, so "now" is not what the line asked for.
    let reply = h.apply_models_line(
        "glm",
        Some("glm-4.6"),
        None,
        false,
        Some(models::SwitchWhen::OnCompaction),
        None,
    );
    assert!(reply.ok, "{:?}", reply.lines);
    assert!(
        reply
            .lines
            .iter()
            .any(|l| l.contains("glm/glm-4.6") && l.contains("when this session next compacts")),
        "{:?}",
        reply.lines
    );
    assert_eq!(
        h.model_name(),
        "deepseek/deepseek-flash",
        "the line names a fold, so nothing has moved yet"
    );

    // A turn's start is not a fold: the switch stays where it is, and this turn runs on the model
    // the session is on.
    let mut seen = Vec::new();
    crate::turn_tail::run_turn(
        &mut h,
        &mut crate::turn_tail::Bare,
        crate::turn_tail::Door::Prompt,
        |h| {
            seen.push(h.model_name());
            Ok(None)
        },
    );
    assert_eq!(seen, vec!["deepseek/deepseek-flash"], "no turn takes it");
    assert!(h.pending_switch.is_some(), "still waiting for the fold");
    assert!(
        warnings(&h, "model_switch_applied").is_empty(),
        "nothing has been made to apply"
    );

    // The fold lands, and with it the switch: the sentence names who wrote the summary.
    h.apply_a_switch_the_fold_brought();
    assert_eq!(h.model_name(), "glm/glm-4.6", "the fold made the switch");
    assert!(h.pending_switch.is_none(), "taken, not carried on");
    let applied = warnings(&h, "model_switch_applied");
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert!(
        applied[0].contains("this session compacted")
            && applied[0].contains("deepseek/deepseek-flash wrote the summary"),
        "{}",
        applied[0]
    );
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!(
        (open, delivered),
        (0, 1),
        "delivered by the fold's apply: {notes:?}"
    );

    // A fold after it finds nothing, and says nothing.
    h.apply_a_switch_the_fold_brought();
    assert_eq!(warnings(&h, "model_switch_applied").len(), 1, "said once");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same moment across a restart: the row comes back still waiting for a FOLD, the next turn's
/// start leaves it alone, and the fold after that is what takes it.
#[test]
fn a_fold_bound_switch_waits_across_a_restart_for_a_fold() {
    let (dir, store, cfg) = scratch("fold-restart");
    {
        let mut one = open(&cfg);
        one.set_provider(Some(on("deepseek", "deepseek-flash")))
            .expect("the first model");
        one.persist_provider_choice()
            .expect("the row follows the switch");
        one.apply_models_line(
            "glm",
            Some("glm-4.6"),
            None,
            false,
            Some(models::SwitchWhen::OnCompaction),
            None,
        );
        let (open, _, _) = switches(&store, &cfg.session_id);
        assert_eq!(open, 1, "the fold-bound switch is in the store too");
        drop(one);
    }

    let mut two = open(&cfg);
    two.restore_provider_choice();
    two.restore_pending_switch();
    assert_eq!(
        two.model_name(),
        "deepseek/deepseek-flash",
        "the open makes nothing"
    );
    let said = warnings(&two, "model_switch_pending");
    assert!(
        said.iter()
            .any(|s| s.contains("when this session next compacts")
                && s.contains("waiting for a fold that had not come")),
        "the restart says which moment it waits for: {said:?}"
    );

    // The next turn's start, which is where a switch that waited for a TURN is applied: this one is
    // not, because a turn is not the fold it named.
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
        vec!["deepseek/deepseek-flash"],
        "a turn's start is not the fold it waits for"
    );
    assert!(two.pending_switch.is_some(), "it still waits");

    two.apply_a_switch_the_fold_brought();
    assert_eq!(two.model_name(), "glm/glm-4.6");
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!(
        (open, delivered),
        (0, 1),
        "delivered by the fold, and once: {notes:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pending line of a session, as the head reads it: the model and the moment word.
fn pending_row(
    registry: &letibot_sessionlog::registry::Registry,
    id: &str,
) -> Option<(String, String)> {
    registry.settings(id).into_iter().find_map(|r| {
        (r.key == letibot_sessionlog::protocol::MODELS_PENDING_KEY)
            .then(|| (r.value, r.choices.join(",")))
    })
}

/// ONE key, two doors. A switch pended at a turn end and a `next-round` line the steering poll has
/// taken up both publish `models.pending`, so a line coming off the stash must put the pended
/// switch's row BACK: dropping the key blinds the head's pending line, its cancel shortcut and a
/// parent's `task_result` until the next full publish, which on an idle session is never.
#[test]
fn a_line_coming_off_the_stash_puts_a_pended_switchs_row_back() {
    let (dir, _store, cfg) = scratch("row-back");
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no file");
    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(cfg.session_id.clone(), "", crate::Sessions::wiring(&cfg))
        .expect("a fresh registry has no session by that name");
    let hub = registry.new_hub(cfg.session_id.clone());
    let mut h = Harness::open_with_registry(&parts, cfg.clone(), hub, None, None, registry.clone())
        .expect("the session opens");
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");

    // A switch pended for the end of the turn, published the way the harness publishes it.
    h.pending_switch = Some(models::PendingSwitch::at(
        Some(on("glm", "glm-4.6")),
        "glm/glm-4.6".into(),
        models::SwitchWhen::TurnEnd,
    ));
    h.publish_settings();
    assert_eq!(
        pending_row(&registry, &cfg.session_id),
        Some(("glm/glm-4.6".to_string(), "turn-end".to_string())),
        "the premise: the pended switch is the row a head draws"
    );

    // The steering poll takes a shortcut line up: the same key, and the later fact.
    h.switch_ask.stash_line(
        "models deepseek/deepseek-flash next-round".into(),
        models::SwitchWhen::NextRound,
    );
    assert_eq!(
        pending_row(&registry, &cfg.session_id),
        Some((
            "deepseek/deepseek-flash".to_string(),
            "next-round".to_string()
        )),
        "the line is the row while it stands"
    );

    // The turn reads it at its boundary: the line is resolved, and the switch that is still pended
    // is the row again.
    let taken = h.switch_ask.resolve().expect("a line resolves");
    assert_eq!(
        taken.map(|a| a.target).unwrap_or_default(),
        "deepseek/deepseek-flash",
        "the line resolved to its own target"
    );
    assert!(
        h.pending_switch.is_some(),
        "the pended switch still waits for its moment"
    );
    assert_eq!(
        pending_row(&registry, &cfg.session_id),
        Some(("glm/glm-4.6".to_string(), "turn-end".to_string())),
        "THE DEFECT: the line coming off took the pended switch's row with it"
    );

    // And with nothing pended the key really goes: a line's own row is dropped when it is over.
    h.pending_switch = None;
    h.publish_settings();
    assert_eq!(pending_row(&registry, &cfg.session_id), None);
    h.switch_ask.stash_line(
        "models deepseek/deepseek-flash next-round".into(),
        models::SwitchWhen::NextRound,
    );
    assert!(pending_row(&registry, &cfg.session_id).is_some());
    assert!(h.switch_ask.resolve().is_some());
    assert_eq!(
        pending_row(&registry, &cfg.session_id),
        None,
        "the line's own row is taken out when the line is gone"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Queue a head's line at a running turn and let the steering poll take it up; whether the poll
/// after that cancels the call in flight.
fn polled(h: &Harness, line: &str) -> bool {
    use letibot_turn::steering::SteeringSource as _;
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.note_switch_facts();
    h.hub.submit_daemon(
        "letibot-mcp",
        "leticode_model",
        letibot_sessionlog::hub::CommandKind::Slash { line: line.into() },
    );
    let mut poll = h.steering();
    let _ = poll.try_next();
    poll.try_next().is_some_and(|m| m.urgent)
}

/// The poll answers the asker, and the boundary that makes the switch may be minutes away: a daemon
/// that dies between the two leaves the switch for the next one.
#[test]
fn a_moment_line_the_poll_answered_survives_a_daemon_that_died_before_the_boundary() {
    for word in ["now", "next-round", "turn-end"] {
        let (dir, store, cfg) = scratch(&format!("poll-{word}"));
        let mut one = open(&cfg);
        one.set_provider(Some(on("deepseek", "deepseek-flash")))
            .expect("the first model");
        one.persist_provider_choice().expect("the row");
        polled(&one, &format!("models glm/glm-4.6 {word}"));
        drop(one);

        let mut two = open(&cfg);
        two.restore_provider_choice();
        two.restore_pending_switch();
        two.apply_a_switch_that_waited();
        assert_eq!(two.model_name(), "glm/glm-4.6", "{word}");
        let (open, delivered, notes) = switches(&store, &cfg.session_id);
        assert_eq!((open, delivered), (0, 1), "{word}: {notes:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A turn-end switch promoted to `now` leaves no open row behind: a restart after a LATER switch
/// would apply it again and move the session back.
#[test]
fn a_promoted_switch_leaves_no_open_row_for_a_restart_to_apply() {
    let (dir, store, cfg) = scratch("promoted");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    h.prompt_in_flight.store(true, Ordering::SeqCst);
    h.set_provider(Some(on("glm", "glm-4.6")))
        .expect("waits for the turn's end");
    h.switch_ask
        .stash_line("models glm/glm-4.6 now".into(), models::SwitchWhen::Now);
    assert!(
        h.read_the_asked_switch(crate::harness::switch_ask::ReadAs::Boundary)
            .expect("read")
    );
    assert_eq!(h.model_name(), "glm/glm-4.6");
    let (open, delivered, notes) = switches(&store, &cfg.session_id);
    assert_eq!((open, delivered), (0, 1), "{notes:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A name nothing answers to is refused where the line is taken up: the call in flight goes on, and
/// the asker is not told that the switch is coming.
#[test]
fn a_moment_line_naming_no_model_is_refused_and_cancels_nothing() {
    let (dir, store, cfg) = scratch("no-such");
    let mut h = open(&cfg);
    h.set_provider(Some(on("deepseek", "deepseek-flash")))
        .expect("the first model");
    assert!(
        !polled(&h, "models no-such-provider now"),
        "a refused switch cancelled the call in flight"
    );
    assert!(warnings(&h, "model_switch_pending").is_empty());
    let refused = warnings(&h, "slash_refused");
    assert!(
        refused.len() == 1 && refused[0].contains("no-such-provider"),
        "{refused:?}"
    );
    assert_eq!(switches(&store, &cfg.session_id).0, 0);
    let _ = std::fs::remove_dir_all(&dir);
}
