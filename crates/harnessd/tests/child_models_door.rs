//! The `/models` door on a CHILD. A child's harness is held by its own thread, so the daemon's slash
//! door never runs for it: the line arrives as a command on the child's hub and `child_command`
//! answers it. A plain `models NAME` there is the switch it is at a root - made where it is read,
//! with the reply saying when it takes and nobody asked - and a line naming a MOMENT is the one that
//! waits.
//!
//! The line a parent's own switch forwards arrives the same way: `tell_the_children` for
//! `--subagents` and `task_model` for one child, both submitted under the parent's identity
//! (`agent:<parent>`). These drive a real parked child through its thread, both ways round, and the
//! status row's `models cancel` through the same door.

use std::time::Duration;

use letibot_harnessd::config::{Config, ProviderConfig};
use letibot_harnessd::harness::serve_child_under;
use letibot_harnessd::sessions::TodoNagClock;
use letibot_harnessd::{Harness, Parts};
use letibot_sessionlog::SessionEvent;
use letibot_sessionlog::hub::{CommandKind, Hub};
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tools::mode::Mode;
use letibot_turn::Endpoint;

mod support;

const PARENT: &str = "s-parent-of-the-modelled-child";

/// A directory that removes itself: a store per run that never goes is a disk filled by the run that
/// finds out.
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&path).expect("the temp directory");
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

/// Two doors of this test's own on a port nothing listens on: a switch is BUILT and recorded here,
/// never called, and no turn is asked for in this file.
fn providers(dir: &std::path::Path) -> std::path::PathBuf {
    let file = dir.join("providers.toml");
    std::fs::write(
        &file,
        "[deepseek]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n\n\
         [glm]\nkey = \"k\"\nurl = \"http://127.0.0.1:9/v1/chat/completions\"\n",
    )
    .expect("the providers file");
    file
}

fn config(store: &std::path::Path, session_id: &str, providers_file: &std::path::Path) -> Config {
    let mut cfg = Config::for_this_box("/tmp");
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    cfg.endpoint = Endpoint::new("127.0.0.1", 1);
    cfg.store = Some(store.to_path_buf());
    cfg.session_id = session_id.to_string();
    // A CHILD, which is the one fact the door reads: the line a parent forwards is the one whose
    // identity is this child's parent with the `agent:` prefix (`a_parents_models_line`).
    cfg.parent_session_id = Some(PARENT.to_string());
    cfg.vocab_gguf = support::vocab::gguf();
    cfg.web_search = None;
    cfg.mode = Mode::ALWAYS_ASK;
    cfg.providers_file = Some(providers_file.to_path_buf());
    // The model the child is on BEFORE the line, so "it moved" and "it did not" are both sayable.
    cfg.provider = Some(ProviderConfig {
        name: "deepseek".into(),
        model: Some("deepseek-flash".into()),
        api_key: None,
        thinking: false,
    });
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

/// The card the child's hub was told to show: its words and its rows. A QUESTION rides the event's
/// `choices` and not its `options` (`answers::pose_question`).
fn card_on(hub: &Hub) -> Option<(String, Vec<String>)> {
    hub.retained().iter().find_map(|e| match &e.event {
        SessionEvent::DecisionRequested {
            summary, choices, ..
        } => Some((summary.clone(), choices.clone())),
        _ => None,
    })
}

/// The switch this child has pended for a moment, as the daemon published it: the target and the
/// moment word. This is the row a head draws under the status line, and the one a parent's
/// `task_result` reads, so a wait only said once in a warning is not a wait another session can see.
fn pending_row(registry: &Registry, child: &str) -> Option<(String, String)> {
    registry.settings(child).into_iter().find_map(|r| {
        (r.key == letibot_sessionlog::protocol::MODELS_PENDING_KEY)
            .then(|| (r.value, r.choices.join(",")))
    })
}

/// The row, when it comes at all: it is written by the same act that says the wait, so a child that
/// never pended is the failure this names.
fn wait_for_pending_row(registry: &Registry, child: &str) -> (String, String) {
    let mut found = None;
    support::wait::wait_until(support::wait::PATIENCE, || {
        found = pending_row(registry, child);
        found.is_some()
    });
    found.unwrap_or_else(|| {
        panic!(
            "no pending-switch row for `{child}` within {:?}",
            support::wait::PATIENCE
        )
    })
}

/// Wait for what a correct build produces in milliseconds, and name the whole log when it does not.
fn wait_for<T>(hub: &Hub, mut what: impl FnMut(&Hub) -> Option<T>) -> T {
    let mut found = None;
    let arrived = support::wait::wait_until(support::wait::PATIENCE, || {
        found = what(hub);
        found.is_some()
    });
    if !arrived {
        panic!(
            "nothing the test waited for arrived within {:?} - the child's log:\n{:#?}",
            support::wait::PATIENCE,
            hub.retained().iter().map(|e| &e.event).collect::<Vec<_>>()
        );
    }
    found.expect("the probe answered, so it left a value")
}

/// A parked child on its own serving thread, with a head at its seat: `run_to_completion`'s order
/// minus the first turn, because between turns is exactly where this door lives.
struct ParkedChild {
    hub: std::sync::Arc<Hub>,
    /// The child's harness publishes its rows here, which is where a pending switch is read from:
    /// the same place a head's `Settings` request is answered from.
    registry: std::sync::Arc<Registry>,
    joined: Option<std::thread::JoinHandle<()>>,
}

fn park_a_child(child: &str, dir: &std::path::Path) -> ParkedChild {
    let path = dir.join("sessions.db");
    let file = providers(dir);
    let cfg = config(&path, child, &file);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let registry = Registry::new();
    let hub = registry.new_hub(child.to_string());
    // Somebody at the seat: a card would be asked only where a head can answer it, so a head here
    // is what makes "no card" a claim about the door and not about an empty seat.
    let _head = hub.attach(
        "tui",
        "operator",
        letibot_sessionlog::protocol::Caps::default(),
        0,
    );
    let mut sub =
        Harness::open_with_registry(&parts, cfg, hub.clone(), None, None, registry.clone())
            .expect("the child opens");
    registry
        .adopt(
            hub.clone(),
            child.to_string(),
            SessionWiring {
                model: "deepseek/deepseek-flash".into(),
                dialect: "qwen".into(),
                endpoint: "http://127.0.0.1:9/v1/chat/completions".into(),
                workspace: "/tmp".into(),
            },
            Some(PARENT.to_string()),
        )
        .expect("the child is in the registry");
    let served_as = child.to_string();
    let served_on = hub.clone();
    let parked = std::thread::Builder::new()
        .name(format!("serve-{child}"))
        .spawn(move || {
            serve_child_under(
                &mut sub,
                &served_on,
                &served_as,
                TodoNagClock::with_window(Duration::from_millis(300)),
            );
        })
        .expect("the child's serving thread starts");
    ParkedChild {
        hub,
        registry,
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

/// `models NAME` at a parked child is the switch it is at a root: made where the child reads it,
/// with the reply saying when it takes and NO card. Between turns there is no call in flight to
/// make two moments differ, and a card here put a child's switch behind a person while the next
/// turn of that conversation ran on the old model.
#[test]
fn a_models_line_at_a_parked_child_switches_at_once() {
    let dir = TempDir::new("harnessd-child-models-plain");
    let child = "s-child-switched-between-turns";
    let kid = park_a_child(child, dir.path());

    // The operator's line, sent to the child's own hub the way a head sends it while viewing it.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "models-the-child".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6".into(),
            },
        ),
        "the line is taken at the child's hub"
    );
    // The switch is said as the line's own reply, in the words that carry WHEN it takes.
    let said = wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("models glm/glm-4.6"))
    });
    assert!(
        said.contains("turns go to glm/glm-4.6 from the next one on"),
        "the reply says the switch was made and when it takes: {said}"
    );
    assert!(
        card_on(&kid.hub).is_none(),
        "a card was posed between turns: {:?}",
        card_on(&kid.hub)
    );
    assert!(
        pending_row(&kid.registry, child).is_none(),
        "a plain line left a wait behind: {:?}",
        pending_row(&kid.registry, child)
    );
    kid.release();
}

/// The PARENT's line is not a question at the child. `tell_the_children` forwards `models NAME` under
/// the parent's identity, and the parent asked once and chose; a card per child would ask the same
/// question N times and leave N switches waiting on N answers.
#[test]
fn a_parents_forwarded_models_line_switches_the_child_without_asking() {
    let dir = TempDir::new("harnessd-child-models-forwarded");
    let child = "s-child-told-the-model";
    let kid = park_a_child(child, dir.path());

    // Exactly what `Harness::tell_the_children` submits for a plain `--subagents` switch.
    assert!(
        kid.hub.submit_daemon(
            format!("agent:{PARENT}"),
            "subagents-model".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6".into(),
            },
        ),
        "the parent's line is taken at the child's hub"
    );
    // The switch is said as the line's own reply: `model_switch_applied` is the code for a switch
    // that had been WAITING for a moment, and this one was made where it was read.
    let made = wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("turns go to glm/glm-4.6"))
    });
    assert!(made.contains("glm/glm-4.6"), "the switch was made: {made}");
    assert!(
        card_on(&kid.hub).is_none(),
        "a parent's instruction asked a card at the child"
    );
    kid.release();
}

/// The same line with the DEFAULT moment spelled out (R421: a parent's `task_model NAME` now sends
/// `models NAME turn-end`) at a child that is PARKED. The word is read at this door and the switch
/// is still made where it is read, because a parked child has no call in flight to wait out. THE
/// RISK this pins is a door that starts KEEPING `turn-end` as a moment to wait for here: a parked
/// child's turn never ends, so a switch waiting for one would never come, and the child would sit
/// on a wait nobody can see it out of.
#[test]
fn a_turn_end_line_at_a_parked_child_is_made_where_it_is_read() {
    let dir = TempDir::new("harnessd-child-models-turn-end-parked");
    let child = "s-child-told-the-turn-end-while-parked";
    let kid = park_a_child(child, dir.path());

    assert!(
        kid.hub.submit_daemon(
            format!("agent:{PARENT}"),
            "task_model".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6 turn-end".into(),
            },
        ),
        "the line is taken at the child's hub"
    );
    let made = wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("turns go to glm/glm-4.6"))
    });
    assert!(made.contains("glm/glm-4.6"), "the switch was made: {made}");
    assert!(
        card_on(&kid.hub).is_none(),
        "the spelled moment asked a card at the child: {:?}",
        card_on(&kid.hub)
    );
    assert!(
        pending_row(&kid.registry, child).is_none(),
        "a parked child was left waiting for a turn that is not running: {:?}",
        pending_row(&kid.registry, child)
    );
    kid.release();
}

/// The whole edge at a child, through the doors a head uses: a line that names a MOMENT pends the
/// child's switch, and the status row's `models cancel` calls that wait off. The row is drawn for
/// any session the head is looking at and the switch it calls off is this child's own field, so the
/// two words reach the one door here too; before this change they were refused as a door a child
/// does not own, which made a drawn word do nothing.
#[test]
fn models_cancel_at_a_parked_child_calls_off_its_waiting_switch() {
    let dir = TempDir::new("harnessd-child-models-cancel");
    let child = "s-child-whose-switch-was-called-off";
    let kid = park_a_child(child, dir.path());

    // The moment word is already the answer, so the child WAITS without switching - and a fold is
    // the one wait a parked child's door can carry, since a parked child's turn never ends.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "models-the-child-waits".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6 on-compaction".into(),
            },
        ),
        "the line is taken at the child's hub"
    );
    let pended = wait_for(&kid.hub, |h| {
        warnings_on(h, "model_switch_pending")
            .into_iter()
            .find(|d| d.contains("glm/glm-4.6"))
    });
    assert!(pended.contains("glm/glm-4.6"), "it waits: {pended}");

    // The row's word, typed at the child.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "models-cancel-the-child".to_string(),
            CommandKind::Slash {
                line: "models cancel".into(),
            },
        ),
        "the cancel is taken at the child's hub"
    );
    let off = wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("called off"))
    });
    assert!(
        off.contains("glm/glm-4.6"),
        "it names what went away: {off}"
    );
    // The same word with nothing waiting is a refusal, not a second silence.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "models-cancel-again".to_string(),
            CommandKind::Slash {
                line: "models cancel".into(),
            },
        ),
        "the second cancel is taken too"
    );
    wait_for(&kid.hub, |h| {
        warnings_on(h, "slash_refused").into_iter().next()
    });
    assert!(
        warnings_on(&kid.hub, "model_switch_applied").is_empty(),
        "a called-off switch never got made"
    );
    kid.release();
}

/// A parent's `task_model NAME on-compaction` at a parked child: the MOMENT is the whole point of the
/// call - the model the child is on writes the summary, the one named takes the round after it - so a
/// line that carries it must not move the child. THE DEFECT, read off the tree: `apply_a_models_line`
/// destructured the parse without its `when` and called `apply_models_line(.., None, ..)`, so this door
/// made the switch the moment it read the line and the fold the caller named had nothing left to land
/// on. The model moving is the red here; the fold that takes the wait is the lib test
/// `a_fold_lands_the_switch_a_parents_line_pended_at_the_child`, which is the only place a child's fold
/// door can be reached (a parked child's harness lives on its own thread, and the child's door has no
/// compact arm to ask one for).
#[test]
fn a_parents_on_compaction_line_waits_for_the_childs_fold() {
    let dir = TempDir::new("harnessd-child-models-on-compaction");
    let child = "s-child-told-to-wait-for-a-fold";
    let kid = park_a_child(child, dir.path());

    // Exactly the line `HarnessTaskRunner::set_model` queues for that call, under the identity it
    // queues it under.
    assert!(
        kid.hub.submit_daemon(
            format!("agent:{PARENT}"),
            "task_model".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6 on-compaction".into(),
            },
        ),
        "the parent's line is taken at the child's hub"
    );

    let said = wait_for(&kid.hub, |h| {
        warnings_on(h, "model_switch_pending")
            .into_iter()
            .find(|d| d.contains("glm/glm-4.6"))
    });
    assert!(
        said.contains("when this session next compacts"),
        "the wait is said with the moment it waits for: {said}"
    );
    // The words that say a switch was MADE where the line was read are `from the next one on`; the
    // wait's own sentence starts with the same four words `turns go to`, so the discriminator is what
    // follows the name, not the name.
    assert!(
        !warnings_on(&kid.hub, "slash")
            .iter()
            .any(|d| d.contains("glm/glm-4.6 from the next one on")),
        "the child moved at the door that was told to wait: {:?}",
        warnings_on(&kid.hub, "slash")
    );
    assert!(
        warnings_on(&kid.hub, "model_switch_applied").is_empty(),
        "a fold has not come, and the switch is said as landed"
    );

    // The wait is a ROW and not only a sentence: this is what a head draws under the status line, and
    // what a parent's `task_result` reads for its child.
    let (target, moment) = wait_for_pending_row(&kid.registry, child);
    assert_eq!(target, "glm/glm-4.6", "the row names the model that waits");
    assert_eq!(
        moment, "on-compaction",
        "and the moment it waits for - the half this door threw away"
    );

    // A parent's line is not a question: the parent asked once and chose, so no card is posed.
    assert!(
        card_on(&kid.hub).is_none(),
        "a line that arrived by message posed a card: {:?}",
        card_on(&kid.hub)
    );

    kid.release();
}

/// The other side, so the fix is not "never apply": a line naming `now` at a parked child is the
/// switch at once. This one is GREEN AT BASE as well (base applied every line at once) and stands as
/// the side a fix that only ever pended would fail.
#[test]
fn a_parents_now_line_moves_the_child_at_once() {
    let dir = TempDir::new("harnessd-child-models-now");
    let child = "s-child-told-to-move-now";
    let kid = park_a_child(child, dir.path());

    assert!(
        kid.hub.submit_daemon(
            format!("agent:{PARENT}"),
            "task_model".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6 now".into(),
            },
        ),
        "the parent's line is taken at the child's hub"
    );

    wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("turns go to glm/glm-4.6"))
    });
    assert!(
        pending_row(&kid.registry, child).is_none(),
        "a switch that was made is still said as waiting"
    );
    assert!(
        card_on(&kid.hub).is_none(),
        "a moment was named, so nothing is asked: {:?}",
        card_on(&kid.hub)
    );

    kid.release();
}

/// A line naming NO moment is the switch it is at a root, in either spelling that names nothing -
/// the bare line and the ask word. There is no card at a child between turns: a call in flight is
/// what makes two moments differ, and a card here only put the child's switch behind a person.
///
/// This is the shape a seat drives with `leticode_model` followed by `leticode_send`: the reply must
/// say the switch was made, and the very next turn of that child's conversation must run on it.
#[test]
fn a_line_naming_no_moment_switches_the_child_at_once() {
    for (n, line) in ["models glm/glm-4.6", "models glm/glm-4.6 when"]
        .iter()
        .enumerate()
    {
        let dir = TempDir::new(&format!("harnessd-child-models-plain-{n}"));
        let child = format!("s-child-naming-no-moment-{n}");
        let kid = park_a_child(&child, dir.path());
        assert!(
            kid.hub.submit_daemon(
                "dead",
                format!("operator-{n}"),
                CommandKind::Slash {
                    line: (*line).to_string(),
                },
            ),
            "{line} is taken at the child's hub"
        );
        let said = wait_for(&kid.hub, |h| {
            warnings_on(h, "slash")
                .into_iter()
                .find(|d| d.contains("models glm/glm-4.6"))
        });
        assert!(
            said.contains("turns go to glm/glm-4.6 from the next one on"),
            "{line}: the reply says the switch was made and when it takes: {said}"
        );
        assert!(
            card_on(&kid.hub).is_none(),
            "{line} named no moment and still asked when: {:?}",
            card_on(&kid.hub)
        );
        assert!(
            pending_row(&kid.registry, &child).is_none(),
            "{line} left a wait behind: {:?}",
            pending_row(&kid.registry, &child)
        );
        kid.release();
    }
}

/// A wait a PARENT'S line pended at a child is cancellable the way a session's own is. `models cancel`
/// reaches the child's `ModelsCancel` arm whoever sent it, but at BASE there was never a wait to call
/// off - the line had already moved the child - so the drawn word had nothing to cancel. The red at
/// base is the "called off" never arriving.
#[test]
fn a_parents_on_compaction_line_is_cancellable_at_the_child() {
    let dir = TempDir::new("harnessd-child-models-on-compaction-cancel");
    let child = "s-child-whose-wait-is-called-off";
    let kid = park_a_child(child, dir.path());

    assert!(
        kid.hub.submit_daemon(
            format!("agent:{PARENT}"),
            "task_model".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6 on-compaction".into(),
            },
        ),
        "the parent's line is taken at the child's hub"
    );
    let (target, _) = wait_for_pending_row(&kid.registry, child);
    assert_eq!(target, "glm/glm-4.6", "the wait the cancel is about");

    // The operator at the child's own head changes their mind.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "operator-changed-mind".to_string(),
            CommandKind::Slash {
                line: "models cancel".into(),
            },
        ),
        "the cancel is taken at the child's hub"
    );
    wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("called off") && d.contains("glm/glm-4.6"))
    });
    assert!(
        warnings_on(&kid.hub, "model_switch_applied").is_empty(),
        "the switch got made on the way to being called off"
    );
    assert!(
        pending_row(&kid.registry, child).is_none(),
        "a switch that was called off is still on the row"
    );

    kid.release();
}
