//! R543: the other moment means what it says. `when: "on-compaction"` is a switch for the FOLD, and
//! a fold is not a turn's end — asked mid-turn the reply is the daemon's own compaction sentence,
//! and the session is still on the model it started on after that turn ends and after the one that
//! follows it. `model_when_mid_turn.rs` proves the turn-end moment stands; this proves the other
//! word does not stand everywhere.
//!
//! One test per binary: `support/world.rs` sets the process's XDG dirs and daemon socket.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::testing::wait_until;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use world::World;

const BRIEF: &str = "brief-marker: say the one line";
const NEXT: &str = "next-marker: and again";

/// The model the session was started on, as `/models` spells it - what the status names while no
/// fold has come. Asserted as a positive value rather than only as "not `MOVED`", because an empty
/// `model` (a head that saw no turn) would satisfy the negative and prove nothing.
const STARTED: &str = "glm/glm-5.4";

/// The model the switch asks for. Nothing in this test should ever reach it.
const MOVED: &str = "glm/glm-4.6";

/// As in `model_when_mid_turn.rs`: the held round is answered once the gate opens, and the turn
/// takes its remaining rounds before it ends.
const TURN_BOUND: Duration = Duration::from_secs(180);

/// The `model` each request the fake received named, in the order they arrived.
fn models(world: &World) -> Vec<String> {
    world
        .fake
        .requests()
        .iter()
        .filter_map(|b| {
            serde_json::from_str::<Value>(b)
                .ok()
                .and_then(|v| v["model"].as_str().map(str::to_string))
        })
        .collect()
}

/// Wait for the turn to settle, reading the daemon four times a second rather than every 2 ms:
/// the reading is a round trip on the socket the turn's own frames come down.
fn wait_for_idle(bridge: &Bridge, session: &str) -> Value {
    let deadline = Instant::now() + TURN_BOUND;
    loop {
        let reading = bridge.status(session);
        if let Ok(v) = &reading
            && v["turn"] == json!("idle")
        {
            return v.clone();
        }
        assert!(
            Instant::now() < deadline,
            "waited {TURN_BOUND:?} for the turn to end; last reading {reading:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn a_switch_asked_for_the_fold_stands_at_no_turn_end() {
    let world = World::start_held("model-when-fold");
    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({ "worktree": world.worktree(), "brief": BRIEF, "vm": false }),
    )
    .expect("the session starts");
    let session = started["session"].as_str().expect("an id").to_string();

    // Mid-turn, so the line is read by the round in flight and answered with its pending sentence.
    wait_until("the brief's round to reach the model", || {
        !world.fake.requests().is_empty()
    });

    let fold = tools::call(
        &bridge,
        "leticode_model",
        &json!({ "session": session, "model": MOVED, "when": "on-compaction" }),
    )
    .expect("a switch for the fold is taken");
    assert_eq!(fold["when"], json!("on-compaction"), "{fold}");
    let said = fold["said"].as_str().unwrap_or_default();
    assert!(
        said.contains("compacts") && said.contains("glm-4.6"),
        "the daemon's own words name the fold, not the turn: {said}"
    );

    // Open the gate. The turn ends, and a conversation of a few rows has no fold due, so the
    // switch stands nowhere and the session's model is still the one it was started on.
    world.hold().release();
    let settled = wait_for_idle(&bridge, &session);
    assert_eq!(
        settled["model"],
        json!(STARTED),
        "a switch for the fold stood at a turn's end: {settled}"
    );
    assert!(
        models(&world).iter().all(|m| m == "glm-5.4"),
        "a request went out on the fold's model before any fold: {:?}",
        models(&world)
    );

    // And a turn later, still none: the next prompt reaches the door the session was started on.
    tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": NEXT }),
    )
    .expect("the next prompt is taken");
    wait_until("the next prompt to reach the model", || {
        world.fake.requests().iter().any(|b| b.contains(NEXT))
    });
    let after = wait_for_idle(&bridge, &session);
    assert_eq!(
        after["model"],
        json!(STARTED),
        "a switch for the fold stood at the next turn's end: {after}"
    );
    assert!(
        models(&world).iter().all(|m| m == "glm-5.4"),
        "the fold's model was sent a request before any fold: {:?}",
        models(&world)
    );
}
