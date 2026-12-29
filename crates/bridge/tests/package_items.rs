//! A package's bound is on its WORK, not on the manager's talk about that work. `leticode_send`
//! hands over an item only when the call says `item: true`; the lines that carry a package along -
//! an answer to its ask, a rebase ask, a green check, a fmt fix - are taken in any number, and the
//! fourth DECLARED item is the one refused, with the reason and the way out.
//!
//! Driven through `tools::call`, the door a seat actually calls, so a build that counts every send
//! fails on BEHAVIOUR: it turns the manager's third follow-up away from the package it is running.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::testing::wait_until;
use serde_json::{Value, json};
use world::World;

const BRIEF: &str = "brief-marker: say the one line";

/// One line through the door in the shape a caller writes it. `queue` so the line is never a steer
/// into a running turn (which is exempt on its own account), and `item` written only when the test
/// declares new work - a follow-up omits it, as a caller does.
fn send(bridge: &Bridge, session: &str, text: &str, item: bool) -> Result<Value, String> {
    let mut args = json!({ "session": session, "text": text, "queue": true });
    if item {
        args["item"] = json!(true);
    }
    tools::call(bridge, "leticode_send", &args)
}

#[test]
fn a_package_takes_follow_ups_in_any_number_and_refuses_the_fourth_item() {
    let world = World::start_held("package-items");
    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({ "worktree": world.worktree(), "brief": BRIEF, "vm": false }),
    )
    .expect("the session starts");
    let session = started["session"].as_str().expect("an id").to_string();
    world.hold().release();
    wait_until("the brief's turn to end", || {
        bridge
            .status(&session)
            .is_ok_and(|s| s["turn"] == json!("idle"))
    });

    // Four follow-ups, in the words a coordinator actually sends a package it is shepherding. The
    // brief was item one and these are not items, so the package is no fuller afterwards.
    for line in [
        "rebase onto origin/main, commit by commit",
        "the check is green, no need to rerun it",
        "fix fmt before the next landing",
        "tell me the tip when you have it",
    ] {
        send(&bridge, &session, line, false).unwrap_or_else(|e| {
            panic!("a follow-up is not an item, so `{line}` is taken: {e}");
        });
    }

    // Declared items now: the brief plus two more fit the cap of three.
    for n in 2..=3 {
        send(
            &bridge,
            &session,
            &format!("item-marker {n}: a piece of work of its own"),
            true,
        )
        .unwrap_or_else(|e| panic!("item {n} is within the cap: {e}"));
    }

    // The fourth declared item is refused, by name and with the move that works.
    let refused = send(
        &bridge,
        &session,
        "item-marker 4: a piece of work of its own",
        true,
    )
    .expect_err("a fourth item is one piece of work too many");
    assert!(refused.contains("a package carries 3 items"), "{refused}");
    assert!(
        refused.contains("package of its own"),
        "the refusal says the way out: {refused}"
    );
    assert!(
        !world
            .fake
            .requests()
            .iter()
            .any(|b| b.contains("item-marker 4")),
        "a refused item reached no turn: {:?}",
        world.fake.requests().len()
    );

    // And the bound is on work, not on the door: the follow-ups keep going after a refusal.
    send(
        &bridge,
        &session,
        "and one more word after the refusal",
        false,
    )
    .expect("a follow-up is still not an item");
    wait_until("the last follow-up to reach the provider", || {
        world
            .fake
            .requests()
            .iter()
            .any(|b| b.contains("one more word after the refusal"))
    });
}
