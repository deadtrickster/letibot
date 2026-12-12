//! The mode door on a CHILD that is sitting between turns. The point a `/mode` line moves is a
//! field of the harness that serves the session, and a subagent's harness is held by its own
//! thread - not by `Sessions::open`, which is what the worker's mode arm reads. Left as a door the
//! child does not own, the operator typing `/mode read-only` while looking at an idle subagent got
//! `child_door_refused` and the subagent stayed where it was. These tests drive a real parked child
//! through the door: the line lands, the point moves, the row is written, and a program's answer to
//! a confirmation is refused for its OWN reason rather than sent to the parent.

use std::time::Duration;

use letibot_harnessd::config::Config;
use letibot_harnessd::harness::serve_child_under;
use letibot_harnessd::modes::ModeStore;
use letibot_harnessd::sessions::TodoNagClock;
use letibot_harnessd::{Dialect, Harness, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tools::mode::Mode;

mod support;

use support::canned;
use support::qwen::a_plain_answer_turn;

/// How long the driver waits for what a correct build produces in milliseconds.
const PATIENCE: Duration = support::wait::PATIENCE;

/// A directory that removes itself, because a test that leaks a store per run eventually fills
/// the disk and the run that finds out is not this one.
struct TempDir(std::path::PathBuf);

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
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(store: &std::path::Path, session_id: &str, at: Mode) -> Config {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.dialect = Dialect::Qwen;
    // Nothing here should fail, and a failure that retried would spend the suite's time behind
    // doubling waits.
    cfg.http_retries = 0;
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    cfg.vocab_gguf = support::vocab::gguf();
    // The point the child stands at before the line: a NARROWING is what the test asks for, so the
    // starting point has to be wider than the answer for "it moved" to mean anything.
    cfg.mode = at;
    cfg
}

fn warnings_on(hub: &Hub, code: &str) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            SessionEvent::Warning {
                code: c, detail, ..
            } if c == code => Some(detail.clone()),
            _ => None,
        })
        .collect()
}

/// Wait until `what` answers, or panic with everything the child's log holds - the log IS the
/// diagnosis for a door that did not run.
fn wait_for<T>(hub: &Hub, mut what: impl FnMut(&Hub) -> Option<T>) -> T {
    let mut found = None;
    let arrived = support::wait::wait_until(PATIENCE, || {
        found = what(hub);
        found.is_some()
    });
    if !arrived {
        panic!(
            "nothing the test waited for arrived within {PATIENCE:?} — the child's log:\n{:#?}",
            hub.retained().iter().map(|e| &e.event).collect::<Vec<_>>()
        );
    }
    found.expect("the probe answered, so it left a value")
}

/// A parked child, mirroring `run_to_completion`'s spawn order: hub, harness, registry adoption
/// naming the parent, first turn, then `serve_child_under` on its own thread - which is the loop
/// the operator's line has to reach.
struct ParkedChild {
    hub: std::sync::Arc<Hub>,
    joined: Option<std::thread::JoinHandle<()>>,
}

fn park_a_child(
    parent: &str,
    child: &str,
    canned: canned::Canned,
    path: &std::path::Path,
    at: Mode,
) -> ParkedChild {
    let mut cfg = config(path, child, at);
    // Cloned rather than moved: `Canned` implements `Drop`, so no field of it can be moved out.
    cfg.endpoint = canned.endpoint.clone();
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let registry = Registry::new();
    let hub = registry.new_hub(child.to_string());
    let mut sub =
        Harness::open_with_registry(&parts, cfg, hub.clone(), None, None, registry.clone())
            .expect("the child opens");
    // Adopted AFTER the open, naming the parent - the one fact that makes this a child.
    registry
        .adopt(
            hub.clone(),
            child.to_string(),
            SessionWiring {
                model: "m".into(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:1".into(),
                workspace: "/tmp".into(),
            },
            Some(parent.to_string()),
        )
        .expect("the child is in the registry");
    // The task it was spawned for - a real turn against the canned server, on this thread, before
    // parking, exactly as the runner does it.
    sub.submit_as_a_normal_session(
        letibot_tools::authorise::Speaker::Operator,
        "do the task, then stop and wait",
    )
    .expect("the first turn answers");
    let hub_for_the_struct = hub.clone();
    let served_as = child.to_string();
    let parked = std::thread::Builder::new()
        .name(format!("serve-{child}"))
        .spawn(move || {
            serve_child_under(
                &mut sub,
                &hub,
                &served_as,
                TodoNagClock::with_window(Duration::from_millis(300)),
            );
        })
        .expect("the child's serving thread starts");
    ParkedChild {
        hub: hub_for_the_struct,
        joined: Some(parked),
    }
}

impl ParkedChild {
    /// End the serving thread the way the daemon would: close its hub, then join.
    fn release(mut self) {
        self.hub.close();
        if let Some(j) = self.joined.take() {
            let _ = j.join();
        }
    }
}

/// `/mode read-only` typed while a head views an IDLE subagent moves THAT subagent: the child's own
/// thread runs the door between turns, the worker's line for the same verb is said on the child's log,
/// the child's row is written, and nothing is left in the queue owing its answer to the parent.
#[test]
fn a_mode_line_at_a_parked_child_moves_that_child_between_turns() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-child-mode-door");
    let path = dir.path().join("sessions.db");
    let parent = "s-parent-of-the-mode-changed-child";
    let child = "s-child-mode-changed-between-turns";
    let parts =
        Parts::load(&config(&path, child, Mode::WRITES_ALLOWED)).expect("the vocabulary must load");
    let canned = canned::Canned::serve_each(
        vec![a_plain_answer_turn(
            &parts.vocab,
            "planning",
            "the task is done",
            30,
        )],
        1,
    );
    drop(parts);

    let kid = park_a_child(parent, child, canned, &path, Mode::WRITES_ALLOWED);
    // The operator's line, sent to the child's own hub the way a head sends it while viewing it.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "mode-the-child".to_string(),
            letibot_sessionlog::CommandKind::Mode {
                name: "read-only".into(),
                consented: false,
            },
        ),
        "the child's hub takes the command"
    );
    let said = wait_for(&kid.hub, |hub| warnings_on(hub, "mode_set").pop());
    assert!(
        said.contains("read-only"),
        "the line names the point it moved to: {said}"
    );
    // And the refusal this branch is against was NOT said: the door ran instead of leaving the word.
    assert!(
        warnings_on(&kid.hub, "child_door_refused").is_empty(),
        "the child's own mode door was left in its queue: {:?}",
        warnings_on(&kid.hub, "child_door_refused")
    );
    // The child's row, in the store the daemon reads at the next open: the point is the child's own
    // and survives a restart. The parent has no row and gets none - the write is per session, and
    // only a root writes the project's.
    let rows = ModeStore::load(&path);
    assert_eq!(
        rows.session(child).map(|(m, _)| m.name),
        Some(Mode::READ_ONLY.name),
        "the child's own row says the point its operator set"
    );
    assert_eq!(
        rows.session(parent).map(|(m, _)| m.name),
        None,
        "a `/mode` aimed at a child never touches its parent"
    );
    kid.release();
}

/// A PROGRAM's answer to this child's mode confirmation does not reach the door - and the sentence
/// it gets back is the reason, not the general one. The general sentence sends the operator to the
/// parent session, which is the wrong place for a card only they can answer.
#[test]
fn a_programs_answer_to_a_childs_mode_consent_is_refused_for_its_own_reason() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-child-mode-consent");
    let path = dir.path().join("sessions.db");
    let parent = "s-parent-of-the-consented-child";
    let child = "s-child-consented-by-a-program";
    let parts =
        Parts::load(&config(&path, child, Mode::WRITES_ALLOWED)).expect("the vocabulary must load");
    let canned = canned::Canned::serve_each(
        vec![a_plain_answer_turn(
            &parts.vocab,
            "planning",
            "the task is done",
            30,
        )],
        1,
    );
    drop(parts);

    let kid = park_a_child(parent, child, canned, &path, Mode::WRITES_ALLOWED);
    // The bridge's own identity, on a command that is a consent rather than an ask.
    assert!(
        kid.hub.submit_daemon(
            letibot_sessionlog::MCP_IDENTITY,
            "consent-the-child".to_string(),
            letibot_sessionlog::CommandKind::ModeConsent {
                req_id: "h1:r1".into(),
                yes: true,
            },
        ),
        "the child's hub takes the command"
    );
    let said = wait_for(&kid.hub, |hub| warnings_on(hub, "child_door_refused").pop());
    // Who may answer and who this was, and the child it was refused in.
    for asked in ["person", "program", child] {
        assert!(said.contains(asked), "`{asked}` is missing from: {said}");
    }
    // Not the general sentence, which would send the operator to the parent for a card they answer
    // where they are standing.
    assert!(
        !said.contains("parent session"),
        "the refusal sends the operator away from the card: {said}"
    );
    // Not the door's own refusal either: without the voice test this answer REACHES
    // `Harness::answer_mode_confirm` and is settled inside it - refused here, because no card is
    // open, and APPLIED when one is. The refusal this test wants is the door's, made of the voice.
    assert!(
        warnings_on(&kid.hub, "mode_consent_refused").is_empty(),
        "a program's answer reached the confirmation door: {said}"
    );
    // Nothing moved: no point, no row.
    assert!(warnings_on(&kid.hub, "mode_set").is_empty(), "{said}");
    assert_eq!(
        ModeStore::load(&path).session(child).map(|(m, _)| m.name),
        None,
        "a refused consent writes no row"
    );
    kid.release();
}

/// The ASK is a program's route and a child answers it itself: `leticode_mode` asks precisely because
/// it may not consent, so the ask that reaches a parked child is run by that child, and its refusal
/// when nobody deciding is attached is the daemon's own words about the point needing a person.
#[test]
fn a_child_between_turns_answers_the_mode_ask_with_the_daemons_own_words() {
    let Some(_) = letibot_harnessd::vocab_gguf() else {
        return;
    };
    let dir = TempDir::new("harnessd-child-mode-ask");
    let path = dir.path().join("sessions.db");
    let parent = "s-parent-of-the-asked-child";
    let child = "s-child-asked-for-a-point";
    let parts =
        Parts::load(&config(&path, child, Mode::WRITES_ALLOWED)).expect("the vocabulary must load");
    let canned = canned::Canned::serve_each(
        vec![a_plain_answer_turn(
            &parts.vocab,
            "planning",
            "the task is done",
            30,
        )],
        1,
    );
    drop(parts);

    let kid = park_a_child(parent, child, canned, &path, Mode::WRITES_ALLOWED);
    assert!(
        kid.hub.submit_daemon(
            letibot_sessionlog::MCP_IDENTITY,
            "ask-the-child".to_string(),
            letibot_sessionlog::CommandKind::ModeConfirm {
                name: "allow-all".into(),
                // The seat the asker names: empty is "this session's own point", which is what
                // `leticode_mode` sends when it aims at the child.
                seat: String::new(),
            },
        ),
        "the child's hub takes the command"
    );
    // Either the point needed nobody and was applied, or a person was needed and the daemon said so
    // in its OWN words. Both are the door running; the one shape that must not appear is the
    // command left in the queue as somebody else's.
    let ran = wait_for(&kid.hub, |hub| {
        warnings_on(hub, "mode_confirm_refused")
            .pop()
            .or_else(|| warnings_on(hub, "mode_set").pop())
            .or_else(|| warnings_on(hub, "mode_unconfirmed").pop())
    });
    assert!(
        warnings_on(&kid.hub, "child_door_refused").is_empty(),
        "the ask was left in the queue rather than answered: {ran}"
    );
    kid.release();
}
