//! The `/models` door on a CHILD sitting between turns. A child's harness is held by its own thread,
//! so the daemon's slash door never runs for it: the line arrives as a command on the child's hub and
//! `child_command` answers it. Left at `apply_a_models_line`, a plain `models NAME` typed while
//! looking at an idle subagent moved the model with no question, which is the switch the operator
//! named that nobody was asked about - the next turn of THAT conversation pays for a cold cache.
//!
//! The one line at a child that is NOT a question is the one a parent's own switch forwards:
//! `tell_the_children` for `--subagents` and `task_model` for one child, both submitted under the
//! parent's identity (`agent:<parent>`). That parent asked once and chose. These drive a real parked
//! child through its thread, both ways round, and the status row's `models cancel` through the same
//! door.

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
    /// The attached head's own id: the card at the child is answered the way a head answers one,
    /// through the hub's submit door, which only speaks for an attached head.
    head_id: String,
    joined: Option<std::thread::JoinHandle<()>>,
}

fn park_a_child(child: &str, dir: &std::path::Path) -> ParkedChild {
    let path = dir.join("sessions.db");
    let file = providers(dir);
    let cfg = config(&path, child, &file);
    let parts = Parts::load(&cfg).expect("the vocabulary must load");
    let registry = Registry::new();
    let hub = registry.new_hub(child.to_string());
    // Somebody at the seat: the card is asked only where a head can answer it, and this is the head
    // that would answer it - the one viewing the child.
    let head = hub.attach(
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
        head_id: head.head_id,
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

/// `models NAME` typed while a head views an IDLE child asks WHEN, and moves nothing. The card is on
/// the child's own hub, priced from the child's own conversation - it is that next turn that pays.
#[test]
fn a_models_line_at_a_parked_child_asks_when_and_moves_nothing() {
    let dir = TempDir::new("harnessd-child-models-ask");
    let child = "s-child-asked-when-between-turns";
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
    let said = wait_for(&kid.hub, |h| {
        warnings_on(h, "slash")
            .into_iter()
            .find(|d| d.contains("models glm/glm-4.6"))
    });
    assert!(
        said.contains("when it should take"),
        "the door answered with the question, not the switch: {said}"
    );
    // The card is real: a decision on the child's hub, with the cold row on it.
    let (summary, options) = wait_for(&kid.hub, |h| card_on(h));
    assert!(
        summary.contains("glm/glm-4.6"),
        "the card names the model it asks about: {summary}"
    );
    assert!(
        options.iter().any(|o| o.contains("tokens go cold")),
        "the card prices the cold turn: {options:?}"
    );
    // And nothing has moved: the switch is the card's answer, and nobody answered it. The word that
    // says a switch was made is the reply's `turns go to …` - `model_switch_applied` is the code for
    // a switch that had been waiting, so it says nothing about this line either way.
    assert!(
        !warnings_on(&kid.hub, "slash")
            .iter()
            .any(|d| d.contains("turns go to glm/glm-4.6")),
        "the child switched with no answer given: {:?}",
        warnings_on(&kid.hub, "slash")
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
            &format!("agent:{PARENT}"),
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

/// The whole edge at a child, through the doors a head uses: the line poses the card, the answer is
/// the `after the next compaction` row, the child WAITS without switching, and the status row's
/// `models cancel` calls that wait off. The row is drawn for any session the head is looking at and
/// the switch it calls off is this child's own field, so the two words reach the one door here too;
/// before this change they were refused as a door a child does not own, which made a drawn word do
/// nothing.
#[test]
fn models_cancel_at_a_parked_child_calls_off_its_waiting_switch() {
    let dir = TempDir::new("harnessd-child-models-cancel");
    let child = "s-child-whose-switch-was-called-off";
    let kid = park_a_child(child, dir.path());

    // The person's line, and the card it poses on the child's own hub.
    assert!(
        kid.hub.submit_daemon(
            "dead",
            "models-the-child-waits".to_string(),
            CommandKind::Slash {
                line: "models glm/glm-4.6".into(),
            },
        ),
        "the line is taken at the child's hub"
    );
    let req_id = wait_for(&kid.hub, |h| {
        h.retained().iter().find_map(|e| match &e.event {
            SessionEvent::DecisionRequested { req_id, .. } => Some(req_id.clone()),
            _ => None,
        })
    });

    // Row 1 of the between-turns card: after the next compaction. Answered through the hub's submit
    // door, which is how a head answers a card - and a child is not in `Sessions::open`, so this is
    // the only route its answer has.
    let frame = kid.hub.submit(
        &kid.head_id,
        "the-person-chose-the-fold",
        kid.hub.head_seq(),
        CommandKind::Answer {
            req_id,
            reply: letibot_sessionlog::Reply::Question(letibot_sessionlog::QuestionAnswer {
                option: Some(1),
                note: None,
                free: None,
                abstain: false,
            }),
        },
    );
    assert!(
        !matches!(frame, letibot_sessionlog::ServerFrame::Rejected { .. }),
        "the answer to the child's card was refused: {frame:?}"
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
