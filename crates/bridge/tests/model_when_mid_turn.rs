//! R543: `leticode_model` asked for a MOMENT. A switch told to wait for the turn's end waits for
//! it — the turn in flight finishes on the model it started on — and the reply says so in the
//! daemon's own words, rather than answering with a silence or a timeout for a switch that did
//! happen.
//!
//! Driven through `tools::call` with the argument the tool grew, so a build that ignores an unknown
//! argument fails on BEHAVIOUR (a plain switch, made now) and not on a compile error.

#[path = "support/world.rs"]
mod world;

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::testing::wait_until;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use world::World;

/// The brief's turn, and the prompt that follows it. Markers, because the fake's bodies are the
/// only place a turn's round and a prompt's words can be read back.
const BRIEF: &str = "brief-marker: say the one line";
const NEXT: &str = "next-marker: and again";

/// The model the switch asks for. The door is the world's `[glm]`; only the model changes.
const MOVED: &str = "glm/glm-4.6";

/// How long the turn in flight is given to end after the gate opens. Measured here at ~23 s: the
/// round the fake held is answered, and the turn takes its remaining rounds on the model it
/// started on before the pended switch stands.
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

/// Wait for the turn to settle, reading the daemon four times a second.
///
/// Not `wait_until`: its 2 ms tick is right for a fact that is already there and wrong here, where
/// the wait is over a turn that has rounds left to run, and the reading is a round trip on the
/// head's socket — the same socket the turn's own frames come down.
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
            "waited {TURN_BOUND:?} for the brief's turn to end; last reading {reading:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[test]
fn a_switch_asked_for_the_turns_end_waits_for_it_and_says_so() {
    let world = World::start_held("model-when-turn-end");
    let bridge = Bridge::new();
    let started = tools::call(
        &bridge,
        "leticode_start",
        &json!({ "worktree": world.worktree(), "brief": BRIEF, "vm": false }),
    )
    .expect("the session starts");
    let session = started["session"].as_str().expect("an id").to_string();

    // Mid-turn: the brief's first round is in the fake's hands and goes no further until the gate
    // opens, so the switch below is asked of a turn that is provably still running.
    wait_until("the brief's round to reach the model", || {
        !world.fake.requests().is_empty()
    });
    let at_first = models(&world);
    assert_eq!(at_first.len(), 1, "{at_first:?}");

    let moved = tools::call(
        &bridge,
        "leticode_model",
        &json!({ "session": session, "model": MOVED, "when": "turn-end" }),
    )
    .expect("a switch at a moment is taken");
    // The reply names the moment, in the daemon's own sentence — and the tool says which moment it
    // was asked for, so the seat is not reading a moment out of prose.
    assert_eq!(moved["when"], json!("turn-end"), "{moved}");
    let said = moved["said"].as_str().unwrap_or_default();
    assert!(
        said.contains("when this turn ends") && said.contains("glm-4.6"),
        "the daemon's own words say when the switch stands: {said}"
    );

    // The turn in flight is NOT on the new model: nothing reached the provider again while it ran.
    assert_eq!(models(&world), at_first, "the round in flight moved");

    // Open the gate. The turn ends on the model it started on — every round it still ran names the
    // old door — and only then does the session's model move.
    world.hold().release();
    let settled = wait_for_idle(&bridge, &session);
    let rounds = models(&world);
    assert!(
        rounds.iter().all(|m| m == "glm-5.4"),
        "the turn in flight finished on the model it started on: {rounds:?}"
    );
    assert_eq!(
        settled["model"],
        json!("glm/glm-4.6"),
        "the switch stands where the turn ended: {settled}"
    );

    tools::call(
        &bridge,
        "leticode_send",
        &json!({ "session": session, "text": NEXT }),
    )
    .expect("the next prompt is taken");
    wait_until(
        "the next turn to reach the model it was switched to",
        || models(&world).last().map(String::as_str) == Some("glm-4.6"),
    );
}
