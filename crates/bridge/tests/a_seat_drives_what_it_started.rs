//! A session a bridge starts is a child of its SEAT, and a seat is never a held session. Once the
//! daemon ended the session the seat must still reach it: a verb and a prompt both reopen it,
//! archived row or not, and another seat is still refused.

#[path = "support/world.rs"]
mod world;

use std::path::Path;

use letibot_bridge::tools::{self, Bridge};
use letibot_harnessd::config::Config;
use letibot_harnessd::sessions::StoreSessions;
use letibot_sessionlog::stop::StopCause;
use letibot_sessionlog::testing::wait_until;
use serde_json::json;
use world::World;

const SEAT: &str = "lab2x1/cc-053ad213";
const CALLER: &str = "cc-053ad213";
const OTHER: &str = "lab2x1/cc-840cabc0";
const VERB: &str = "/models glm/glm-4.6 now";

/// End the session the way the reaper does: the daemon lets go of it and its row is archived.
fn daemon_closes(world: &World, session: &str) {
    assert!(
        world
            .registry
            .close_session(session, StopCause::DaemonClose),
        "the daemon held the session"
    );
    letibot_tokencore::Store::open(&world.store())
        .expect("the store")
        .set_archived(session, true, Some("owner closed"))
        .expect("the archive");
}

fn send(bridge: &Bridge, session: &str, text: &str) -> Result<serde_json::Value, String> {
    tools::call(
        bridge,
        "leticode_send",
        &json!({ "session": session, "text": text }),
    )
}

#[test]
fn a_seat_still_drives_a_session_the_daemon_closed() {
    // SAFETY: `setsid` takes no arguments; a head may not attach from a tool call's own group.
    unsafe {
        libc::setsid();
    }
    let world = World::start("seat-drives");
    // The daemon's own store reader, which a resume asks: `harnessd` installs it at its start.
    let mut cfg = Config::for_this_box(Path::new(&world.worktree()));
    cfg.store = Some(world.store());
    world
        .registry
        .set_source(StoreSessions::open(&cfg).expect("the store's reader"));
    let first = Bridge::new().with_seat_id(SEAT).with_caller(Some(CALLER));
    let started = tools::call(
        &first,
        "leticode_start",
        &json!({ "worktree": world.worktree(), "brief": "say the one line", "vm": false }),
    )
    .expect("the session starts");
    let session = started["session"].as_str().expect("an id").to_string();
    let row = || {
        letibot_bridge::store::open_read(&world.store(), "session", None)
            .ok()?
            .session(&session)
            .ok()?
    };
    wait_until("the session's row, parented to the seat", || {
        row().is_some_and(|r| r.parent_session_id.as_deref() == Some(CALLER))
    });
    wait_until("the brief's turn to end", || {
        !world.fake.requests().is_empty()
            && first
                .status(&session)
                .is_ok_and(|s| s["turn"] == json!("idle"))
    });

    // The bridge that held it, a verb first: the line `/retry` rides.
    daemon_closes(&world, &session);
    wait_until("the bridge to see its head closed", || {
        first.status(&session).is_err()
    });
    let ran = send(&first, &session, VERB).expect("the same bridge drives its own session");
    assert_eq!(ran["command"], json!("models"), "{ran}");

    // A bridge that came back under the same seat and never held it.
    drop(first);
    daemon_closes(&world, &session);
    let stranger = Bridge::new().with_seat_id(OTHER);
    let why = send(&stranger, &session, VERB).expect_err("another seat's session");
    assert!(why.contains("is a subagent of"), "{why}");

    let second = Bridge::new().with_seat_id(SEAT);
    let ran = send(&second, &session, VERB).expect("the seat came back and drives it");
    assert_eq!(ran["command"], json!("models"), "{ran}");

    drop(second);
    daemon_closes(&world, &session);
    let third = Bridge::new().with_seat_id(SEAT);
    let sent = send(&third, &session, "next-marker: carry on").expect("a prompt reopens it");
    assert_eq!(sent["queued"], json!(true), "{sent}");
    wait_until("the prompt to reach the model", || {
        world
            .fake
            .requests()
            .iter()
            .any(|b| b.contains("next-marker"))
    });
}
