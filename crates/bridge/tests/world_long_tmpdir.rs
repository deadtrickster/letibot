//! The scripted world under a temp dir as long as a Mac's: its daemon's sockets still bind.
//! One test per binary: `scratch_root` reads `TMPDIR` once per process.

#[path = "support/world_scripted.rs"]
mod world;

use std::os::unix::net::UnixStream;

use letibot_bridge::daemon;
use letibot_bridge::tools::Bridge;
use letibot_sessionlog::server::peer_socket_path;
use letibot_sessionlog::testing::wait_until;
use world::{Script, World};

#[test]
fn a_world_under_a_sixty_character_tmpdir_serves_and_runs_a_turn() {
    let stem = format!("/tmp/lb-long-{}-", std::process::id());
    let long = letibot_testenv::TempDir::at(format!("{stem:x<60}"));
    assert_eq!(long.path().as_os_str().len(), 60);
    let mut env = letibot_testenv::EnvGuard::lock();
    env.set("TMPDIR", long.path());

    // As long as the longest tag a test in this crate gives a world or its rooms.
    let mut world = World::start("projects-linked-far", vec![Script::Text("ok".into())]);
    let dials = |w: &World| {
        for socket in [w.socket.clone(), peer_socket_path(&w.socket)] {
            UnixStream::connect(&socket).unwrap_or_else(|e| panic!("{}: {e}", socket.display()));
        }
    };
    dials(&world);
    // The bridge resolves a folder's socket from the environment, so both name one directory.
    assert_eq!(daemon::rundir(), world.rundir);
    assert_eq!(world.socket.parent(), Some(world.rundir.as_path()));

    let bridge = Bridge::new();
    bridge
        .start(
            &world.worktree(),
            "say ok",
            None,
            "always-ask",
            None,
            None,
            None,
        )
        .expect("the bridge starts a session");
    wait_until("the turn to reach the provider", || {
        !world.fake.requests().is_empty()
    });
    drop(bridge);

    world.restart();
    dials(&world);
}
