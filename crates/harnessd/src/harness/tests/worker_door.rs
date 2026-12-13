//! The worker's half of the door census, in `crates/harnessd/tests/a_finished_child_is_not_counted_running.rs`.
//! A parked child has no thread, so a later turn runs on the daemon's worker (`Sessions::turn_held`)
//! and says its ending through `a_child_turn_ended`. That door takes no `Door`, so it owes one row
//! for every worker door at once, and the integration file cannot reach it: the trees and the
//! function are the crate's own.

use super::*;
use crate::facts::still_there;
use crate::harness::trees::{Tree, Trees};
use letibot_sessionlog::registry::SessionWiring;

/// What the worker's turn came back with: the words that belong on the row beside its ending.
const ANSWER: &str = "The tests passed, and nothing of mine is left open.";

fn a_reply() -> Reply {
    Reply {
        text: ANSWER.into(),
        metrics: Vec::new(),
        rounds: 1,
        tool_calls: 0,
        truncated: false,
    }
}

/// The worker's world with no harness in it: a parent the registry knows, a hub to say the row on,
/// and a tree holding this child's slot - the two things `a_child_turn_ended` asks for.
fn a_parent_holding_the_childs_slot() -> (
    Arc<letibot_sessionlog::registry::Registry>,
    Trees,
    Arc<letibot_sessionlog::hub::Hub>,
) {
    let registry = letibot_sessionlog::registry::Registry::new();
    let parent: Arc<letibot_sessionlog::hub::Hub> = registry.new_hub("s-parent".to_string());
    registry
        .adopt(parent.clone(), "the parent", SessionWiring::default(), None)
        .expect("the registry holds the parent");
    // A host that starts nothing: this door reads the slot and the hub, and the watcher set it
    // settles into needs a host to exist, not to run.
    let host: Arc<dyn letibot_tools::exec::ProcessHost> =
        crate::testing::ChildTable::holding(Vec::new());
    let trees = Trees::default();
    trees.register(
        "s-parent",
        Tree {
            watch: crate::jobwatch::JobWatchers::new(&host, &parent, None),
            slots: std::sync::Arc::new(std::sync::Mutex::new(vec![(
                "s-child".to_string(),
                std::sync::Arc::new(TaskSlot::new("s-parent")),
            )])),
            point: std::sync::Arc::new(std::sync::Mutex::new(
                letibot_tools::mode::Mode::ALWAYS_ASK,
            )),
        },
    );
    (registry, trees, parent)
}

fn the_row(parent: &letibot_sessionlog::hub::Hub) -> letibot_sessionlog::view::SubagentView {
    parent
        .snapshot()
        .subagents
        .into_iter()
        .find(|s| s.session_id == "s-child")
        .expect("the child has a row on its parent's hub")
}

/// A child parked on a job of its own is woken by a parent's message and run HERE, not on a thread
/// of its own: the row must go from `held` to `done` with the turn's words, or the parent counts a
/// child that answered as work still on the wall. `somebody_spoke` and `settled_before` are the two
/// facts `turn_held` reads around the turn, and `open` is what the child still holds after it.
#[test]
fn the_workers_door_says_a_parked_childs_ending_with_its_words() {
    let (registry, trees, parent) = a_parent_holding_the_childs_slot();
    parent.publish(letibot_sessionlog::event::SessionEvent::Subagent {
        subagent_id: "s-child".into(),
        state: "held".into(),
        prompt: waiting_where(&["j71070".to_string()]),
        role: "coder".into(),
        task: "run the tests and hand off".into(),
        model: "deepseek/deepseek-chat".into(),
        answer: None,
        slug: "the-tests".into(),
    });
    assert!(
        still_there(&the_row(&parent).state),
        "the shape this starts from is one the count holds as running"
    );

    a_child_turn_ended(
        &registry,
        &trees,
        "s-parent",
        "s-child",
        true,
        true,
        &[],
        &Some(Ok(a_reply())),
    );

    let row = the_row(&parent);
    assert_eq!(row.state, "done", "the row reads {row:?}");
    assert!(
        !still_there(&row.state),
        "`done` is not a word the count keeps on the wall"
    );
    assert_eq!(
        row.answer.as_deref(),
        Some(ANSWER),
        "the turn's own words belong on the row with its ending"
    );
    assert_eq!(
        row.task, "run the tests and hand off",
        "an ending said with empty fields does not unsay the brief the spawn gave"
    );
}
