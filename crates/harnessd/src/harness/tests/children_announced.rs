//! A session's OPEN announces the children it already has. A child the store says is running is
//! either one this open brings back - whose spawn thread publishes its own `opening`/`running`
//! seconds later - or one this daemon already holds, which `subagent_record::decide` answers
//! `Leave` for: nothing spawns it, so nothing says a word about it, and a parent reopened inside
//! one daemon (`a parked session, a /resume`) drew no row for a child that was working the whole
//! time. The door is [`TaskRunner::announce_children`], taken at the open.

use std::sync::Arc;

use letibot_sessionlog::hub::Hub;
use letibot_sessionlog::registry::{Registry, SessionWiring};
use letibot_tokencore::store::{Store, SubagentRun};

use super::*;

const PARENT: &str = "s-announce-parent";
const CHILD: &str = "s-announce-child";

fn wiring(cfg: &Config) -> SessionWiring {
    SessionWiring {
        model: cfg.model.clone(),
        dialect: "qwen".into(),
        endpoint: "127.0.0.1:1".into(),
        workspace: cfg.workspace.display().to_string(),
    }
}

/// A scratch directory that removes itself.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let p = letibot_sessionlog::testing::scratch_root().join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        std::fs::create_dir_all(&p).expect("the scratch directory");
        Scratch(p)
    }

    fn store(&self) -> std::path::PathBuf {
        self.0.join("sessions.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A parent session on a temp store, its hub in a registry - the shape every open has: the
/// session is registered before it is opened, so a child's row has a hub to land on.
fn a_parent(dir: &Scratch) -> (Harness, Arc<Registry>) {
    let mut cfg = Config::for_this_box(&dir.0);
    cfg.dialect = crate::Dialect::Qwen;
    cfg.store = Some(dir.store());
    cfg.session_id = PARENT.into();
    cfg.vocab_gguf = None;
    cfg.endpoint = letibot_turn::Endpoint::new("127.0.0.1", 1);
    cfg.http_retries = 0;
    cfg.endpoint_waits = Vec::new();
    at_always_ask(&mut cfg);
    let parts = Parts::load(&cfg).expect("the byte vocabulary loads");
    *parts.mode_store.write().unwrap() = crate::modes::ModeStore::default();
    let registry = Registry::new();
    let hub = registry.new_hub(PARENT.to_string());
    registry
        .adopt(hub.clone(), PARENT.to_string(), wiring(&cfg), None)
        .expect("the parent is registered");
    let h = Harness::open_with_registry(&parts, cfg, hub, None, None, registry.clone())
        .expect("the parent opens");
    (h, registry)
}

/// The child's record, as a daemon that is running it leaves it, written on a connection of its
/// own - the row a restart reads.
fn a_record(dir: &Scratch, instance: &str, state: &str, helper: bool) {
    let store = Store::open_private(&dir.store()).expect("a connection of its own");
    let spec = letibot_tools::builtins::task::TaskSpec {
        helper,
        ..Default::default()
    };
    store
        .put_subagent_run(&SubagentRun {
            child_id: CHILD.into(),
            parent_id: PARENT.into(),
            state: state.into(),
            prompt: "port the widgets".into(),
            spec_json: crate::subagent_record::RecordedSpec::of(&spec).to_json(),
            instance: instance.into(),
            resumes: 0,
            outcome: None,
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: 1,
            updated_ms: 1,
        })
        .expect("the child's record");
}

/// The child, held live by this daemon: its hub is in the registry, which is the fact `decide`
/// reads as `held` and the reason nothing is spawned.
fn a_live_child(registry: &Registry) {
    let hub = registry.new_hub(CHILD.to_string());
    registry
        .adopt(
            hub,
            CHILD.to_string(),
            SessionWiring {
                model: "local".into(),
                dialect: "qwen".into(),
                endpoint: "127.0.0.1:1".into(),
                workspace: String::new(),
            },
            Some(PARENT.to_string()),
        )
        .expect("the child is registered");
}

/// Every state the parent's hub holds for the child, oldest first.
fn child_rows(hub: &Hub) -> Vec<String> {
    hub.retained()
        .iter()
        .filter_map(|e| match &e.event {
            letibot_sessionlog::event::SessionEvent::Subagent {
                subagent_id, state, ..
            } if subagent_id == CHILD => Some(state.clone()),
            _ => None,
        })
        .collect()
}

/// The operator's item: a child that is `running` and already here is announced by the parent's
/// own open, so `task_result` and the pane see it. It is the case nothing announced: `decide`
/// answers `Leave` for a child this daemon holds, and `Leave` spawns nothing to say a word.
#[test]
fn a_parent_open_announces_a_child_this_daemon_already_holds() {
    let dir = Scratch::new("announce-live");
    let (mut h, registry) = a_parent(&dir);
    a_record(&dir, registry.instance(), "running", false);
    a_live_child(&registry);

    h.restore_after_restart();

    let hub = registry.get(PARENT).expect("the parent's hub");
    assert_eq!(
        child_rows(&hub),
        vec!["running"],
        "the parent's own open announces a child it already holds, or the pane and `task_result` \
         read a parent with a child they were never told about"
    );
}

/// And the row carries the child's facts, not only its state: the pane draws the task, the role
/// and the name from the ONE event, and a parent that came back has no other row for it.
#[test]
fn the_announced_row_carries_the_childs_own_facts() {
    let dir = Scratch::new("announce-facts");
    let (mut h, registry) = a_parent(&dir);
    a_record(&dir, registry.instance(), "running", false);
    a_live_child(&registry);

    h.restore_after_restart();

    let hub = registry.get(PARENT).expect("the parent's hub");
    let said = hub.retained().into_iter().find_map(|e| match e.event {
        letibot_sessionlog::event::SessionEvent::Subagent {
            subagent_id,
            state,
            task,
            role,
            slug,
            ..
        } if subagent_id == CHILD => Some((state, task, role, slug)),
        _ => None,
    });
    let (state, task, role, slug) = said.expect("the child is announced");
    assert_eq!(state, "running");
    assert_eq!(task, "port the widgets", "the subtask it was given");
    // The record's own words for the two that name it: `coder` is `task`'s default role, and the
    // name is derived from the prompt for a record written before children had names.
    assert_eq!(role, "coder");
    assert!(!slug.is_empty(), "a child is drawn by its name");
}

/// A tool's helper is not the model's child: `decide` retires one rather than resuming it, and
/// twelve `digest` part readers were once handed to a model as twelve subagents.
#[test]
fn a_helpers_record_is_not_announced_as_a_child() {
    let dir = Scratch::new("announce-helper");
    let (mut h, registry) = a_parent(&dir);
    a_record(&dir, registry.instance(), "running", true);
    a_live_child(&registry);

    h.restore_after_restart();

    let hub = registry.get(PARENT).expect("the parent's hub");
    assert!(
        child_rows(&hub).is_empty(),
        "a helper is nobody's child: {:?}",
        child_rows(&hub)
    );
}

/// A child whose row has ended is not this door's business: its ending was said when it happened,
/// and a parent opening again is not news about it.
#[test]
fn a_child_that_ended_is_not_announced_by_a_later_open() {
    let dir = Scratch::new("announce-ended");
    let (mut h, registry) = a_parent(&dir);
    a_record(&dir, registry.instance(), "done", false);

    h.restore_after_restart();

    let hub = registry.get(PARENT).expect("the parent's hub");
    assert!(
        child_rows(&hub).is_empty(),
        "an ended child is not `running` again: {:?}",
        child_rows(&hub)
    );
}
