//! The snapshot's half of *is it stuck?* - a `gating` row carries the step its gate is
//! running and the end of that step's output, so a person reading the pane does not have to
//! open a file on the daemon's box to find out whether anything is happening.

use letibot_tokencore::store::{
    Approval, MergePriority, MergeState, Move, NewReview, ReviewKind, ReviewState, Store,
};

use super::gate;

/// A store with one approved branch whose landing row is `gating`, and a gate that is running a
/// step in `wt` - the state a person asks about.
fn gating_row(tag: &str) -> (Store, std::path::PathBuf, String) {
    let dir = letibot_testenv::temp_dir().join(format!(
        "letibot-snapshot-{tag}-{}-{}",
        std::process::id(),
        gate::now_ms()
    ));
    std::fs::create_dir_all(&dir).expect("the fixture's directory");
    let store = Store::open(&dir.join("sessions.db")).expect("the store");
    let repo = dir.display().to_string();
    store
        .enqueue_review(
            &NewReview {
                id: "r-one".into(),
                repository: repo.clone(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-one".into(),
                branch: "agent/one".into(),
                worktree: None,
                base_sha: "a".repeat(40),
                head_sha: "b".repeat(40),
                brief: "make the widget blue".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: "enqueued".into(),
            },
            "test",
            gate::now_ms(),
        )
        .expect("the review row");
    assert!(
        store
            .move_review(
                "r-one",
                ReviewState::Waiting,
                ReviewState::Reviewing,
                &Move::new("test", "claimed"),
                gate::now_ms(),
            )
            .expect("the claim"),
        "the review is claimed"
    );
    assert!(
        store
            .approve_review(
                "r-one",
                &Approval {
                    expect: ReviewState::Reviewing,
                    expect_owner: None,
                    reviewed_sha: "b".repeat(40),
                    reviewed_base: String::new(),
                    by: "reviewer:sub-1".into(),
                    reasons: vec!["fine".into()],
                    files: vec![],
                    commands: vec![],
                    why: "accepted".into(),
                    merge_id: "m-one".into(),
                },
                gate::now_ms(),
            )
            .expect("the approval"),
        "the approval makes the merge row"
    );
    assert!(
        store
            .move_merge(
                "m-one",
                MergeState::Queued,
                MergeState::Gating,
                &Move::new("test", "gating it"),
                gate::now_ms(),
            )
            .expect("the move"),
        "the landing is gating"
    );
    (store, dir, repo)
}

/// A `gating` landing's row carries the step its gate is on, and the end of that step's output -
/// the snapshot is what the pane reads, so this is the field that makes *is it stuck?* a question
/// the pane can answer.
#[test]
fn a_gating_rows_snapshot_carries_the_step_its_gate_is_running() {
    let (store, dir, repo) = gating_row("gating");
    let wt = dir.join("landing");
    std::fs::create_dir_all(&wt).expect("the landing tree");
    let log = dir.join("step.log");
    std::fs::write(&log, "building\nrunning 3 tests\ntest two ... ok\n").expect("the log");
    gate::watch(&wt, &repo);
    gate::watch_step(&wt, "cargo test --offline --workspace", 2, 4, &log);

    let snap = super::snapshot(&store);
    let row = snap
        .merges
        .iter()
        .find(|m| m.id == "m-one")
        .expect("the landing is in the snapshot");
    let g = row
        .running_gate
        .as_ref()
        .expect("a gating row carries its running step");
    assert_eq!((g.step, g.of), (2, 4), "which step of how many");
    assert_eq!(g.command, "cargo test --offline --workspace");
    assert!(
        g.tail.contains("test two ... ok"),
        "the end of what it has written: {:?}",
        g.tail
    );
    assert_eq!(
        g.log_bytes,
        std::fs::metadata(&log).expect("the log").len(),
        "and how much it has written in all"
    );

    // The step ends, and the row says nothing it cannot prove - the entry is cleared however the
    // step returned (a `Drop` guard), so a finished gate is not drawn as running for ever.
    drop(gate::step_guard(&wt));
    let after = super::snapshot(&store);
    assert!(
        after
            .merges
            .iter()
            .find(|m| m.id == "m-one")
            .expect("the row")
            .running_gate
            .is_none(),
        "no step is running, so there is no tail to draw"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A landing that is not `gating` carries no running step: the field is about the step the gate is
/// on now, and a `queued` row is not running one. A `queued` row waiting on the TARGET's gate reads
/// the target's, which is the same read on the same function (`snapshot`'s targets).
#[test]
fn a_row_that_is_not_gating_carries_no_running_step() {
    let (store, dir, repo) = gating_row("queued");
    let wt = dir.join("landing");
    std::fs::create_dir_all(&wt).expect("the landing tree");
    let log = dir.join("step.log");
    std::fs::write(&log, "still going\n").expect("the log");
    gate::watch(&wt, &repo);
    gate::watch_step(&wt, "cargo build", 1, 2, &log);
    store
        .move_merge(
            "m-one",
            MergeState::Gating,
            MergeState::Queued,
            &Move::new("test", "back in line"),
            gate::now_ms(),
        )
        .expect("the move");

    let snap = super::snapshot(&store);
    let row = snap
        .merges
        .iter()
        .find(|m| m.id == "m-one")
        .expect("the row");
    assert_eq!(row.state, "queued");
    assert!(
        row.running_gate.is_none(),
        "a queued landing is running no step: {:?}",
        row.running_gate
    );
    drop(gate::step_guard(&wt));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A live row's own moves survive a window full of other rows' work. The pane's history for one
/// row is filtered out of `recent`, which holds the last [`super::RECENT_MOVES`] moves across the
/// queue, so on a busy queue a waiting row was drawn with no history at all.
#[test]
fn a_live_rows_own_moves_are_in_the_snapshot_whatever_else_the_queue_has_done() {
    let (store, dir, repo) = gating_row("per-row");
    // Enough other rows' moves to push m-one's own out of the window many times over: each row is
    // enqueued (one move) and blocked (a second).
    for n in 0..super::RECENT_MOVES {
        let id = format!("r-other-{n}");
        store
            .enqueue_review(
                &NewReview {
                    id: id.clone(),
                    repository: repo.clone(),
                    target: "main".into(),
                    kind: ReviewKind::Branch,
                    session_id: format!("s-other-{n}"),
                    branch: format!("agent/other-{n}"),
                    worktree: None,
                    base_sha: "a".repeat(40),
                    head_sha: "c".repeat(40),
                    brief: "another branch".into(),
                    priority: MergePriority::Subagent,
                    fixes: None,
                    evidence: "enqueued".into(),
                },
                "test",
                gate::now_ms(),
            )
            .expect("the other row");
        assert!(
            store
                .move_review(
                    &id,
                    ReviewState::Waiting,
                    ReviewState::Blocked,
                    &Move::new("test", "the reviewer could not start"),
                    gate::now_ms(),
                )
                .expect("the move")
        );
    }

    let snap = super::snapshot(&store);
    let mine: Vec<&letibot_sessionlog::event::QueueMove> = snap
        .recent
        .iter()
        .filter(|m| m.entry_id == "m-one")
        .collect();
    assert!(
        !mine.is_empty(),
        "the landing's own moves are in the window: {:?}",
        snap.recent.iter().map(|m| &m.entry_id).collect::<Vec<_>>()
    );
    assert!(
        mine.iter().any(|m| m.to == "gating"),
        "including the move that put it where it is: {mine:?}"
    );
    assert!(
        mine.len() <= super::RECENT_MOVES_PER_ROW,
        "and no more of them than a row's history needs: {mine:?}"
    );
    assert!(
        snap.recent.len() >= super::RECENT_MOVES,
        "the window itself is unchanged: {}",
        snap.recent.len()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A gating row whose published gate_live row belongs to a dead daemon carries `died` (not a
/// running step) in the snapshot the head pane draws.
#[test]
fn a_gate_row_whose_daemon_is_dead_is_marked_died_in_the_snapshot() {
    let (store, dir, repo) = gating_row("dead-gate");
    store
        .gate_began(&letibot_tokencore::store::LiveGate {
            repository: repo.clone(),
            run_id: "dead-1".into(),
            kind: "land".into(),
            target: "main".into(),
            entry: "m-one".into(),
            sha: "b".repeat(40),
            host: "local".into(),
            dir: dir.display().to_string(),
            step: 4,
            of_step: 7,
            command: "cargo nextest run".into(),
            step_ms: 1,
            started_ms: 1,
            stop_by: String::new(),
            stop_why: String::new(),
            owner: "lab2x1/4000000/0".into(),
            owner_pid: 4_000_000,
            owner_host: "lab2x1".into(),
            pid: 0,
        })
        .unwrap();
    let snap = super::snapshot(&store);
    let g = snap
        .merges
        .iter()
        .find(|m| m.id == "m-one")
        .and_then(|m| m.running_gate.as_ref())
        .expect("the dead gate row is carried as died");
    assert!(g.died, "not a gate running: {g:?}");
    assert_eq!(g.step, 4);
    assert_eq!(g.command, "cargo nextest run");
    let _ = std::fs::remove_dir_all(&dir);
}
