//! The other half of a restart onto a live package: `takeover: true` stops the session that holds
//! the worktree and starts there, so the branch has one writer and not two. The stop is the
//! caller's act, said back in the answer as a warning naming whom it stopped.

use std::path::Path;
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::tools::Bridge;
use letibot_sessionlog::SessionOrigin;
use letibot_sessionlog::client::HeadClient;
use letibot_sessionlog::protocol::{Caps, ServerFrame};
use letibot_tokencore::store::OwnerKind;
use letibot_tools::lifecycle::OWNER_JSON;

#[path = "support/world.rs"]
mod world;
use world::World;

const SEAT: &str = "lab2x1/cc-restart-lead";
const BRIEF: &str = "restart-marker: pick the package up where it stopped";
const PATIENCE: Duration = Duration::from_secs(60);

/// Say the world's folder IS a package's tree the way the box says it: the owner root above the
/// worktree carries `owner.json`, kind `package`, naming the session the tree was cut for.
fn stamp_as_packages_tree(worktree: &Path, owner: &str) {
    let root = worktree.parent().expect("a worktree sits in an owner root");
    std::fs::write(
        root.join(OWNER_JSON),
        serde_json::json!({
            "owner": owner,
            "box_id": letibot_tools::lifecycle::box_id(),
            "kind": OwnerKind::Package.word(),
            "repo": worktree.display().to_string(),
            "created_ms": 1,
            "lease_ms": 1,
        })
        .to_string(),
    )
    .expect("the package's stamp lands above its worktree");
}

/// The sessions the daemon holds live that a program opened — the writers this rule speaks about.
/// Sorted, and NOT every live session: the review queue's `s-gatekeeper-…` session lives on every
/// folder's daemon and joins its live list whenever it likes, so a set of all live sessions is not
/// the fact under test.
fn package_sessions(socket: &Path) -> Vec<String> {
    if !daemon::is_up(socket) {
        return Vec::new();
    }
    let (mut client, hello, _reader) =
        HeadClient::attach(socket, "", 0, "remote", "restart-probe", Caps::default())
            .expect("a head attaches to ask the daemon what it holds");
    let _ = client.detach();
    let mut live: Vec<String> = match hello {
        ServerFrame::Hello { sessions, .. } => sessions
            .into_iter()
            .filter(|b| b.live && b.origin == SessionOrigin::Package)
            .map(|b| b.session_id)
            .collect(),
        other => panic!("expected a Hello, got {other:?}"),
    };
    live.sort();
    live
}

/// Wait until the daemon holds `want` live, saying what it did hold when it never did.
fn wait_until_live(socket: &Path, want: &str, said: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let live = package_sessions(socket);
        if live.iter().any(|s| s == want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{said}: the daemon holds {live:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait until the daemon's live writers are exactly `want` — one branch, one of them.
fn wait_until_live_is(socket: &Path, want: &[String], said: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let live = package_sessions(socket);
        if live == want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{said}: the daemon holds {live:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_takeover_stops_the_live_original_and_starts_in_its_worktree() {
    let world = World::start_a_seats_child("restart-takeover", SEAT, &[]);
    let original = world.session.clone();
    let worktree = world.worktree();
    stamp_as_packages_tree(Path::new(&worktree), &original);
    wait_until_live(
        &world.socket,
        &original,
        "the daemon is live with the package's session",
    );
    let before = package_sessions(&world.socket);

    let bridge = Bridge::new().with_seat_id(SEAT);
    let started = bridge
        .start_with_takeover(
            &worktree,
            BRIEF,
            None,
            "writes-allowed",
            None,
            Some(false),
            None,
            None,
            true,
            false,
        )
        .expect("`takeover` stops the live original and starts here");
    let session = started["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    assert_ne!(session, original, "a new session, not the one it took over");

    // The stop is said back: a caller that reads its own answer knows whose work it interrupted.
    let warnings = started["warnings"].as_array().cloned().unwrap_or_default();
    assert!(
        warnings.iter().any(|w| {
            w["code"] == serde_json::json!("worktree_taken_over")
                && w["said"].as_str().is_some_and(|s| s.contains(&original))
        }),
        "the answer says it stopped `{original}` to take the worktree: {started}"
    );

    // One writer: the original has left the daemon's live set, the restart is in it, and nothing
    // else moved.
    let mut expected = before.clone();
    expected.retain(|s| *s != original);
    expected.push(session.clone());
    expected.sort();
    wait_until_live_is(
        &world.socket,
        &expected,
        "the takeover left the worktree with one writer",
    );
}
