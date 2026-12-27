//! A package daemon past its scope's age restarts at an idle point with the bridge's head still
//! attached. The bridge sees the `Bye`, and the next `leticode_send` reaches the daemon that
//! replaced it in a fresh scope.

#[path = "support/world.rs"]
mod world;

use std::time::Duration;

use letibot_bridge::tools::{self, Bridge};
use letibot_sessionlog::hub::CommandKind;
use letibot_sessionlog::protocol::PromptDelivery;
use letibot_sessionlog::registry::now_ms;
use letibot_sessionlog::testing::wait_until;
use serde_json::{Value, json};
use world::World;

const DAY: u64 = 24 * 60 * 60 * 1000;

/// A head may not be attached from a tool call's process group (`peer::in_daemon_tree`), and a
/// fixture run from inside a session is in one.
fn leave_the_tools_process_group() {
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot; a failure leaves this
    // process where it was.
    unsafe {
        libc::setsid();
    }
}

fn row(bridge: &Bridge, session: &str) -> Option<Value> {
    bridge.list()["sessions"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|s| s["session"] == session)
        .cloned()
}

fn send(bridge: &Bridge, session: &str, text: &str) -> Result<Value, String> {
    tools::call(
        bridge,
        "leticode_send",
        &json!({ "session": session, "text": text }),
    )
}

fn prompt(text: &str) -> CommandKind {
    CommandKind::Prompt {
        text: text.into(),
        attachments: Vec::new(),
        context: None,
        from: None,
        delivery: PromptDelivery::Queue,
    }
}

fn reached(world: &World, text: &str) -> bool {
    world.fake.requests().iter().any(|b| b.contains(text))
}

#[test]
fn a_held_session_is_driven_again_after_its_daemon_restarts_for_scope_age() {
    leave_the_tools_process_group();
    // The quiet window covers only the moment until the opening prompt is queued. From there the
    // held turn keeps the aged daemon, however long the bridge's first attach takes.
    // SAFETY: one test per binary, set before any daemon reads it.
    unsafe { std::env::set_var("LETIBOT_REEXEC_QUIET_MS", "10000") };
    let mut world = World::start_held_with("age-relink", |cfg| {
        cfg.scope_started_ms = Some(now_ms() - DAY - 60_000);
        cfg.restart_after = Some(Duration::from_millis(DAY));
    });
    let session = world.session.clone();
    let hub = world.registry.get(&session).expect("the session's hub");
    assert!(
        hub.submit_daemon("operator", "opening", prompt("opening-marker: zero")),
        "the opening prompt was not queued"
    );
    wait_until("the opening turn to be held at the model", || {
        reached(&world, "opening-marker")
    });
    let bridge = Bridge::new();

    let attached = bridge
        .attach(&world.worktree(), &session, false)
        .expect("the bridge drives the session");
    assert_eq!(attached["watch_only"], json!(false), "{attached}");
    send(&bridge, &session, "first-marker: one").expect("a send before the restart");
    assert!(
        !world.daemon_stopped(),
        "an aged daemon restarted with a turn in flight"
    );

    world.hold().release();
    wait_until("the first line to reach the model", || {
        reached(&world, "first-marker")
    });
    wait_until("the aged daemon to restart at an idle point", || {
        world.daemon_stopped()
    });
    assert!(
        world.registry.is_restarting(),
        "the stop was not a restart, so its jobs were not kept"
    );
    wait_until("the bridge to see the Bye", || {
        row(&bridge, &session).is_none_or(|r| !r["closed"].is_null())
    });

    // What the bridge's reopen starts: a daemon in a fresh scope on the same socket.
    world.restart_with(|cfg| cfg.scope_started_ms = Some(now_ms()));
    send(&bridge, &session, "after-marker: two").expect("a send after the age restart");
    wait_until("the line after the age restart to reach the model", || {
        reached(&world, "after-marker")
    });
    let row = row(&bridge, &session).expect("the session is held again");
    assert!(row["closed"].is_null(), "held on a closed link: {row}");
    assert_eq!(row["watch_only"], json!(false), "driving, as before: {row}");
}
