//! A restart of a package whose original is STILL LIVE in its worktree is refused, and the refusal
//! names the holder, the tree and the word that would have the tree anyway. A package's worktree is
//! one branch cut for one session; two live sessions in it write that branch from two places.

use std::path::Path;
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::tools::{Bridge, REJECT_WORKTREE_HELD};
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
/// worktree carries `owner.json`, kind `package`, naming the session the tree was cut for. A restart
/// mints a different id, and that difference is the whole incident.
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
/// folder's daemon and joins its live list whenever it likes, so a count or a set of all live
/// sessions is not the fact under test.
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

#[test]
fn a_restart_of_a_package_whose_original_is_live_is_refused_and_names_it() {
    let world = World::start_a_seats_child("restart-refused", SEAT, &[]);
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
    let refused = bridge
        .start(
            &worktree,
            BRIEF,
            None,
            "writes-allowed",
            None,
            Some(false),
            None,
        )
        .expect_err("a package's tree with a live session in it is not started into");
    assert!(
        refused.starts_with(REJECT_WORKTREE_HELD),
        "the refusal is the one a caller can test for: {refused}"
    );
    assert!(
        refused.contains(&original),
        "the refusal names the session that holds the tree: {refused}"
    );
    assert!(
        refused.contains(&worktree),
        "the refusal names the tree it would have written: {refused}"
    );
    assert!(
        refused.contains("takeover: true"),
        "the refusal says what would have the tree anyway: {refused}"
    );
    // A refusal starts nothing: the daemon holds what it held, no new session.
    assert_eq!(
        package_sessions(&world.socket),
        before,
        "a refusal starts nothing: {refused}"
    );
}
