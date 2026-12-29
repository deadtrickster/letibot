//! A restart of a package whose original has ENDED is the ordinary start it always was: nothing
//! live holds the worktree, so no refusal and no takeover. This is the case the guard must leave
//! alone — a package resumed after its session closed is the normal way a package comes back.

use std::path::Path;
use std::time::{Duration, Instant};

use letibot_bridge::daemon;
use letibot_bridge::head::Head;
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
/// worktree carries `owner.json`, kind `package`, naming the session the tree was cut for. With that
/// in place the only thing that can refuse the start is a live session, which is what this test
/// removes.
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
/// folder's daemon, so a set of all live sessions is not the fact under test. A daemon that has
/// ended holds nothing.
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

/// Wait until the daemon no longer holds `want` live.
fn wait_until_gone(socket: &Path, want: &str, said: &str) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let live = package_sessions(socket);
        if !live.iter().any(|s| s == want) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{said}: the daemon holds {live:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// End `session` the way its own head's `/close` does — through the bridge's head, which is the
/// path `leticode_stop` takes: the worktree is free when the daemon has acked the close, not when
/// the test decided so.
fn end_the_session(worktree: &str, session: &str) {
    let d = daemon::resolve(Path::new(worktree)).expect("the folder's daemon resolves");
    let h = Head::attach_named(&d, session, daemon::IDENTITY)
        .expect("a head attaches to close the package's session");
    h.stop().expect("the head's close lands");
}

#[test]
fn a_restart_after_the_original_ended_starts_as_today() {
    let world = World::start_a_seats_child("restart-after", SEAT, &[]);
    let original = world.session.clone();
    let worktree = world.worktree();
    stamp_as_packages_tree(Path::new(&worktree), &original);
    wait_until_live(
        &world.socket,
        &original,
        "the daemon is live with the package's session",
    );
    end_the_session(&worktree, &original);
    wait_until_gone(
        &world.socket,
        &original,
        "the close took the original out of the live set",
    );

    let bridge = Bridge::new().with_seat_id(SEAT);
    let started = bridge
        .start(
            &worktree,
            BRIEF,
            None,
            "writes-allowed",
            None,
            Some(false),
            None,
        )
        .expect("nothing live holds the worktree, so the start runs as it did before the guard");
    let session = started["session"]
        .as_str()
        .expect("a session id")
        .to_string();
    assert_ne!(
        session, original,
        "a new session on the ended one's worktree"
    );
    // Which of the two it is depends on whether the daemon outlived its last session: still up,
    // this start opened a session on it (`new`); gone, this start is the one that spawned it and
    // the daemon opened its own first (`daemon`). Both are the start that ran before the guard.
    let opened = started["session_opened"].as_str().unwrap_or_default();
    assert!(
        matches!(opened, "new" | "daemon"),
        "`session_opened` says {opened}: {started}"
    );
    // Nothing was stopped, and the answer says so by not saying otherwise.
    assert!(
        started["warnings"]
            .as_array()
            .map(|w| w.is_empty())
            .unwrap_or(true),
        "nothing was stopped, so nothing is reported stopped: {started}"
    );
    wait_until_live(&world.socket, &session, "the restart is live here");
}
