//! `leticode_start` whose brief's first round is a gated call: the bridge's deciding head is in the
//! session's hub before the turn starts, so the card is that head's from the first moment and has
//! no reason to be relayed to another session.

#[path = "support/world_scripted.rs"]
mod world;

use std::time::{Duration, Instant};

use letibot_bridge::tools::Bridge;
use letibot_sessionlog::event::SessionEvent;
use letibot_sessionlog::testing::wait_for;
use serde_json::json;
use world::{Script, World};

const PATIENCE: Duration = Duration::from_secs(60);

#[test]
fn a_starts_first_card_belongs_to_its_own_bridge_head() {
    let script = vec![
        Script::ToolCall {
            id: "call_write_1".into(),
            name: "write".into(),
            arguments: json!({"path": "new.rs", "content": "fn a() {}\n"}),
        },
        Script::Text("done".into()),
    ];
    let world = World::start("start-head-race", script);
    let bridge = Bridge::new();
    let started = bridge
        .start(
            &world.worktree(),
            "write new.rs",
            None,
            "always-ask",
            None,
            Some(false),
            None,
        )
        .expect("the bridge starts a session");
    let session = started["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    let hub = world.registry.get(&session).expect("the session's hub");

    let end = Instant::now() + PATIENCE;
    while hub.snapshot().open_decisions.is_empty() {
        assert!(Instant::now() < end, "the brief's call raised no card");
        std::thread::sleep(Duration::from_millis(10));
    }

    // The hub's own order: who was attached when the turn started and when the card went up.
    let order = hub_order(&hub);
    let head = order
        .iter()
        .position(|e| matches!(e, Seen::Head))
        .unwrap_or(usize::MAX);
    let turn = order
        .iter()
        .position(|e| matches!(e, Seen::Turn))
        .expect("a turn started");
    let card = order
        .iter()
        .position(|e| matches!(e, Seen::Card))
        .expect("a card was raised");
    assert!(
        head < turn && head < card,
        "the bridge's head attached after the brief's turn started or its card was raised: \
         {order:?}"
    );
    // The hub has the card before the bridge's head has read it off the socket.
    let asks = wait_for("the card to reach the starting bridge", || {
        let asks = bridge.asks(&session).expect("the started session's asks");
        asks["asks"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
            .then_some(asks)
    });
    assert_eq!(
        asks["asks"].as_array().map(Vec::len),
        Some(1),
        "the card is the starting bridge's own ask: {asks}"
    );
}

#[derive(Debug)]
enum Seen {
    Head,
    Turn,
    Card,
}

/// The hub's retained events, reduced to the three this test orders. Not an attach's backlog: a
/// resume from seq N starts at N + 1 and seq 0 gets a snapshot, so neither replays event 1, which
/// can be the head's own `HeadAttached`.
fn hub_order(hub: &letibot_sessionlog::hub::Hub) -> Vec<Seen> {
    hub.retained()
        .into_iter()
        .filter_map(|e| match e.event {
            SessionEvent::HeadAttached { kind, identity, .. }
                if kind == letibot_bridge::daemon::HEAD_KIND
                    && identity == letibot_bridge::daemon::IDENTITY =>
            {
                Some(Seen::Head)
            }
            SessionEvent::TurnStarted { .. } => Some(Seen::Turn),
            SessionEvent::DecisionRequested { .. } => Some(Seen::Card),
            _ => None,
        })
        .collect()
}
