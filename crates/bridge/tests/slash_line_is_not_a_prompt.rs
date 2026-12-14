//! R543: a slash line a seat sends is a COMMAND, not a prompt. `leticode_send {"/models …"}` runs
//! the verb (the model moves, and the line reaches no turn as a prompt row); a verb this door does
//! not run is refused with the pointer, and nothing is queued; a line that begins with a PATH is
//! still the prompt it looks like.
//!
//! Driven through `tools::call`, so a build without the rule fails on BEHAVIOUR: it delivers the
//! verb's words to the model as a prompt and moves nothing.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::testing::wait_until;
use serde_json::json;
use world::World;

const BRIEF: &str = "brief-marker: say the one line";
const NEXT: &str = "next-marker: and again";

/// The model the slash line asks for. The door is the world's `[glm]`; only the model changes.
const MOVED: &str = "glm/glm-4.6";
const MOVED_SHORT: &str = "glm-4.6";

/// Every request body the fake received. A prompt's words are IN these, which is what makes
/// "was this line a prompt?" a reading rather than an argument.
fn bodies(world: &World) -> Vec<String> {
    world.fake.requests()
}

/// The `model` each request named, in the order they arrived. A body whose read was cut short by a
/// cancelled call names nothing and is left out.
fn models(world: &World) -> Vec<String> {
    bodies(world)
        .iter()
        .filter_map(|b| {
            serde_json::from_str::<serde_json::Value>(b)
                .ok()
                .and_then(|v| v["model"].as_str().map(str::to_string))
        })
        .collect()
}

#[test]
fn a_slash_line_is_run_and_never_delivered_as_a_prompt() {
    let world = World::start_held("slash-line");
    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({ "worktree": world.worktree(), "brief": BRIEF, "vm": false }),
    )
    .expect("the session starts");
    let session = started["session"].as_str().expect("an id").to_string();
    wait_until("the brief's round to reach the model", || {
        !world.fake.requests().is_empty()
    });

    // 1. A verb this door does not run is refused, and the refusal says where it goes. Nothing is
    // queued at the session: the turn in flight sees no new row.
    let refused = tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": "/gate grant adj-1" }),
    )
    .expect_err("an operator's verb is not run from a seat's send");
    assert!(
        refused.contains("head") && refused.contains("leticode_model"),
        "the refusal names where a slash line goes and what does the switch: {refused}"
    );
    assert_eq!(
        bodies(&world).len(),
        1,
        "a refused slash line reached no turn as a prompt: {:?}",
        bodies(&world)
    );

    // 2. The model verb IS run. The line is a command, so the model moves; and its words appear in
    // no request body, because no turn was asked to read them.
    let ran = tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": format!("/models {MOVED} now") }),
    )
    .expect("the model verb runs as the command it is");
    assert!(
        ran.to_string().contains(MOVED_SHORT),
        "the reply carries the daemon's answer, which names where the session went: {ran}"
    );

    world.hold().release();
    wait_until("the brief's turn to end", || {
        bridge
            .status(&session)
            .is_ok_and(|s| s["turn"] == json!("idle"))
    });
    tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": NEXT }),
    )
    .expect("the next prompt is taken");
    wait_until("a turn to reach the model the slash line named", || {
        models(&world).iter().any(|m| m == MOVED_SHORT)
    });
    assert!(
        bodies(&world)
            .iter()
            .all(|b| !b.contains("/models glm/glm-4.6")),
        "the slash line was delivered to the model as a prompt: {:?}",
        bodies(&world)
    );

    // 3. A line that begins with a path is what it reads as: a prompt. It reaches the provider.
    tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": "/home/dead/x is broken" }),
    )
    .expect("a path is an ordinary prompt");
    wait_until("the prompt to reach the provider", || {
        bodies(&world)
            .iter()
            .any(|b| b.contains("/home/dead/x is broken"))
    });
}
