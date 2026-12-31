//! A deploy replaces a package's daemon underneath the head that is HOLDING it. The holder is owed
//! one quiet line naming the build, and a session it can still drive: never
//! `failed: the daemon closed this connection`. Measured on every package a re-exec moved onto a new
//! build (2026-12-31, three in one night): the goodbye carried the plain `daemon shutting down`
//! fallback, so a handover read as a death and the session - which was alive the whole time - was
//! reported as failed to whoever was waiting on it.

#[path = "support/world.rs"]
mod world;

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::head::Head;
use letibot_bridge::push;
use letibot_sessionlog::protocol::bye;
use letibot_sessionlog::testing::wait_until;
use serde_json::Value;
use world::World;

/// Generous: everything here is something a correct build produces in a second or two.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long the channel stays watched for a line that must not come.
const QUIET: Duration = Duration::from_secs(8);

/// The build the replaced daemon names in its goodbye: what a re-exec reads off disk.
const BUILD: &str = "deadbeef1234";

/// A head may not be attached from a tool call's process group (`peer::in_daemon_tree`), and a
/// fixture run from inside a session is in one.
fn leave_the_tools_process_group() {
    // SAFETY: `setsid` takes no arguments and returns -1 where it cannot; a failure leaves this
    // process where it was.
    unsafe {
        libc::setsid();
    }
}

fn kind(note: &Value) -> &str {
    note["params"]["meta"]["event"].as_str().unwrap_or("")
}

fn content(note: &Value) -> &str {
    note["params"]["content"].as_str().unwrap_or("")
}

fn reached(world: &World, text: &str) -> bool {
    world.fake.requests().iter().any(|b| b.contains(text))
}

#[test]
fn an_update_sits_a_held_head_back_in_and_says_one_quiet_line_naming_the_build() {
    leave_the_tools_process_group();
    let mut world = World::start("update-held");
    // SAFETY: one test per binary, and both are set before the head, the channel or any start.
    unsafe {
        // The per-session channel file, inside the fixture rather than the box's rundir.
        std::env::set_var("XDG_RUNTIME_DIR", world.dir.path().join("run"));
        // Nothing on this PATH is a launcher or a `harnessd`, so a head that tried to PLACE a
        // daemon in the deploy's gap would be refused instead of starting a rogue one. Relinking
        // asks for the daemon the launcher brings up - here `restart` - and never installs one.
        std::env::set_var("PATH", world.dir.path().join("empty-path"));
    }
    std::fs::create_dir_all(world.dir.path().join("run")).expect("the rundir");
    std::fs::create_dir_all(world.dir.path().join("empty-path")).expect("an empty PATH");
    let worktree = world.worktree();
    let session = world.session.clone();

    let head = Arc::new(
        Head::attach(
            &daemon::resolve(Path::new(&worktree)).expect("the daemon resolves"),
            &session,
        )
        .expect("the head attaches"),
    );
    let (tx, rx) = mpsc::channel();
    let _outbox = push::watch(&head, Arc::new(push::Rules::none()));
    _outbox.attach(tx);
    assert!(!head.watch_only, "a holder's head drives its session");

    head.prompt("first-marker: one")
        .expect("a prompt reaches the session");
    wait_until("the first turn to reach the model", || {
        reached(&world, "first-marker")
    });

    // The deploy: the old build says which one takes over, then the gap a re-exec leaves - the
    // socket unbound, and the new build's own start binding it again.
    world.registry.close_for_restart_saying(bye::updated(BUILD));
    world.restart();

    // One line, naming the build, and it does not say anything failed.
    let note = rx
        .recv_timeout(PATIENCE)
        .expect("the handover is said to whoever holds the session");
    assert_eq!(kind(&note), "updated", "{note}");
    assert!(
        content(&note).contains(BUILD),
        "the line names the build that took over: {note}"
    );
    assert!(
        !content(&note).contains("failed"),
        "a session that survived its daemon was reported as a failure: {note}"
    );

    // The same head, on the new daemon, still holding and still driving.
    let snap = head.snapshot();
    assert!(
        snap.closed.is_none(),
        "the head took the goodbye as the end of the link: {snap:?}"
    );
    assert_eq!(snap.updates, 1, "one handover survived: {snap:?}");
    assert!(
        !snap.relinking,
        "still reopening when the line was already said: {snap:?}"
    );
    assert!(!head.is_over(), "the link is over");
    head.prompt("after-marker: two")
        .expect("the session is drivable after the update");
    wait_until(
        "the turn after the update to reach the model on the new daemon",
        || reached(&world, "after-marker"),
    );

    // The install is one fact: it is said once. Whatever else arrives in the window belongs to the
    // session's own work, and none of it may call an update a failure.
    let deadline = Instant::now() + QUIET;
    let mut said = 1;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Ok(note) = rx.recv_timeout(left) else {
            break;
        };
        assert_ne!(
            kind(&note),
            "failed",
            "an update was reported as a failure: {note}"
        );
        if kind(&note) == "updated" {
            said += 1;
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    assert_eq!(said, 1, "one install was said more than once");
}
