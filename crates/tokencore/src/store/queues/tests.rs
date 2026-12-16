//! The two queues' store, asserted against the v23 table's defects:
//! every test here would fail on the v23 table, which had whole-row upserts, no owner, no
//! history, no lease, no binding of a verdict to a commit and a recovery that moved every row.

use super::*;

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "letibot-queues-{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    fn db(&self) -> std::path::PathBuf {
        self.0.join("sessions.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn review(id: &str, repo: &str) -> NewReview {
    NewReview {
        id: id.into(),
        repository: repo.into(),
        target: "main".into(),
        kind: ReviewKind::Branch,
        session_id: "s-child".into(),
        branch: format!("agent/{id}"),
        worktree: Some(format!("/wt/{id}")),
        base_sha: "base".into(),
        head_sha: "head1".into(),
        brief: "do the thing".into(),
        priority: MergePriority::Subagent,
        fixes: None,
        evidence: "enqueued".into(),
    }
}

fn claim(owner: &str) -> LeaseClaim {
    LeaseClaim {
        owner: owner.into(),
        pid: 42,
        host: "box".into(),
        build: "test".into(),
    }
}

/// A wake reads the rows it still has business with, not the whole table. Nothing deletes a
/// review row, so a reading that selects every row ever and filters in Rust grows with the box's
/// history.
#[test]
fn only_the_states_asked_for_are_read_and_an_old_row_never_comes_back() {
    let d = TempDir::new("live");
    let s = Store::open(&d.db()).unwrap();
    for (id, repo) in [
        ("r1", "/repo"),
        ("r2", "/repo"),
        ("r3", "/repo"),
        ("r4", "/repo"),
        ("r5", "/repo"),
        ("elsewhere", "/other"),
    ] {
        let mut n = review(id, repo);
        n.session_id = format!("s-{id}");
        assert!(s.enqueue_review(&n, "test", 10).unwrap());
    }
    let mv = |said: &'static str| Move::new("test", said);
    for (id, to) in [
        ("r2", ReviewState::Reviewing),
        ("r3", ReviewState::Rejected),
        ("r4", ReviewState::Withdrawn),
        ("r5", ReviewState::Blocked),
    ] {
        assert!(
            s.move_review(id, ReviewState::Waiting, to, &mv("moved"), 20)
                .unwrap(),
            "{id} to {to:?}"
        );
    }

    let ids = |rows: Vec<ReviewRow>| -> Vec<String> { rows.into_iter().map(|r| r.id).collect() };
    assert_eq!(
        ids(s
            .review_rows_in(Some("/repo"), &ReviewState::QUEUED)
            .unwrap()),
        vec!["r1".to_string(), "r2".to_string(), "r5".to_string()],
        "the live rows of this repository, and neither a rejected nor a withdrawn one"
    );
    assert_eq!(
        ids(s.review_rows_in(None, &[ReviewState::Blocked]).unwrap()),
        vec!["r5".to_string()],
        "one state, across every repository"
    );
    assert_eq!(
        ids(s
            .review_rows_in(Some("/other"), &ReviewState::QUEUED)
            .unwrap()),
        vec!["elsewhere".to_string()],
        "a repository is read on its own"
    );
    assert!(
        s.review_rows_in(None, &[]).unwrap().is_empty(),
        "no state asked for is no row read"
    );
    // The unfiltered reading is unchanged: the same six rows, every state.
    assert_eq!(s.review_rows(None).unwrap().len(), 6);
}

/// The age a bounded reading means is the row's LAST move: a row born days ago and touched now is
/// recent, and a row nothing has touched since the bound is not read at all - both queues, because
/// a wake reads the two the same way.
#[test]
fn only_the_rows_touched_inside_the_bound_are_read() {
    let d = TempDir::new("since");
    let s = Store::open(&d.db()).unwrap();
    // A wall clock, so `now - a day` is a real instant rather than a number below the epoch.
    let day: u64 = 24 * 60 * 60 * 1000;
    let now: u64 = 2_000_000_000_000;
    let since = now - day;
    let old = since - 5 * day;
    let ids = |rows: Vec<ReviewRow>| -> Vec<String> { rows.into_iter().map(|r| r.id).collect() };
    assert!(
        s.enqueue_review(&review("r-old", "/repo"), "test", old)
            .unwrap()
    );
    assert!(
        s.enqueue_review(&review("r-new", "/repo"), "test", now)
            .unwrap()
    );
    assert_eq!(
        ids(s.review_rows_since(since).unwrap()),
        vec!["r-new".to_string()],
        "the row whose last move is five days before the bound is not read"
    );
    // Touched inside the bound, and it is read - the birth is not what its age is.
    assert!(
        s.move_review(
            "r-old",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("d", "on it"),
            now - 1,
        )
        .unwrap()
    );
    assert_eq!(
        ids(s.review_rows_since(since).unwrap()),
        vec!["r-old".to_string(), "r-new".to_string()],
        "oldest first, as the whole table is read"
    );
    assert_eq!(s.review_rows(None).unwrap().len(), 2, "nothing is deleted");

    // The merge queue's half: a landing born of an approval days ago, and one born now.
    for (id, merge, at) in [("r-mold", "m-old", old), ("r-mnew", "m-new", now)] {
        assert!(s.enqueue_review(&review(id, "/repo"), "test", at).unwrap());
        assert!(
            s.approve_review(
                id,
                &Approval {
                    expect: ReviewState::Waiting,
                    expect_owner: None,
                    reviewed_sha: "head1".into(),
                    reviewed_base: "base1".into(),
                    by: "reviewer:g#1".into(),
                    reasons: vec![],
                    files: vec![],
                    commands: vec![],
                    why: "accepted".into(),
                    merge_id: merge.into(),
                },
                at,
            )
            .unwrap()
        );
    }
    let merges: Vec<String> = s
        .merge_rows_since(since)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(merges, vec!["m-new".to_string()]);
    assert_eq!(s.merge_rows(None).unwrap().len(), 2);
    // A landing that moves today is read today, whatever the age of the approval it was born of.
    assert!(
        s.move_merge(
            "m-old",
            MergeState::Queued,
            MergeState::Gating,
            &Move::new("d", "the gate is running it"),
            now - 2,
        )
        .unwrap()
    );
    let merges: Vec<String> = s
        .merge_rows_since(since)
        .unwrap()
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(merges, vec!["m-old".to_string(), "m-new".to_string()]);
}

/// A move is conditional on the state it expects, and every move that happened is history.
/// On v23 `put_merge_entry` overwrote the whole row from a snapshot, so a second writer's stale
/// view silently undid the first's move and no record said either had happened.
#[test]
fn a_move_from_a_state_the_row_left_is_refused_and_every_real_move_is_recorded() {
    let d = TempDir::new("cas");
    let s = Store::open(&d.db()).unwrap();
    assert!(
        s.enqueue_review(&review("r1", "/repo"), "test", 10)
            .unwrap()
    );
    assert!(
        !s.enqueue_review(&review("r1", "/repo"), "test", 11)
            .unwrap(),
        "the same id enqueued twice is one row"
    );

    let first = Move::new("daemon-a", "a reviewer is on it")
        .set("owner", "daemon-a")
        .set("deadline_ms", 1_000u64);
    assert!(
        s.move_review(
            "r1",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &first,
            20
        )
        .unwrap()
    );
    // A second actor that read `waiting` before the first moved it: refused, nothing written.
    let stale = Move::new("daemon-b", "me too").set("owner", "daemon-b");
    assert!(
        !s.move_review(
            "r1",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &stale,
            21
        )
        .unwrap()
    );
    let row = s.review_row("r1").unwrap().unwrap();
    assert_eq!(row.owner, "daemon-a");
    assert_eq!(row.state, ReviewState::Reviewing);
    assert_eq!(row.state_ms, 20, "time in state is measured from the move");
    assert_eq!(row.created_ms, 10);

    // The owner guard: only the owner moves a row it holds.
    let not_mine = Move::new("daemon-b", "steal").owned_by("daemon-b");
    assert!(
        !s.move_review(
            "r1",
            ReviewState::Reviewing,
            ReviewState::Waiting,
            &not_mine,
            22
        )
        .unwrap()
    );

    let history = s.transitions("review", "r1").unwrap();
    let moves: Vec<_> = history
        .iter()
        .map(|t| (t.from_state.clone(), t.to_state.clone(), t.by.clone()))
        .collect();
    assert_eq!(
        moves,
        vec![
            (None, "waiting".to_string(), "test".to_string()),
            (
                Some("waiting".to_string()),
                "reviewing".to_string(),
                "daemon-a".to_string()
            ),
        ],
        "two moves happened and two are recorded — the refused ones are not"
    );
    assert_eq!(history[1].why, "a reviewer is on it");

    // Append-only, by trigger.
    assert!(
        s.conn()
            .execute("UPDATE queue_transition SET why = 'rewritten'", [])
            .is_err()
    );
    assert!(
        s.conn()
            .execute("DELETE FROM queue_transition", [])
            .is_err()
    );
}

/// The read a follower takes: every move after its own place, oldest first, one repository's
/// rows no more special than another's - the caller's cursor is what passes a move it does not
/// want, so a move of another folder's queue is never read a second time.
#[test]
fn the_moves_after_a_cursor_are_read_once_and_in_order() {
    let d = TempDir::new("after");
    let s = Store::open(&d.db()).unwrap();
    assert_eq!(s.last_transition_seq().unwrap(), 0, "a fresh store");
    s.enqueue_review(&review("r1", "/repo"), "test", 10)
        .unwrap();
    s.enqueue_review(&review("r2", "/other"), "test", 11)
        .unwrap();
    s.enqueue_review(&review("r3", "/repo"), "test", 12)
        .unwrap();
    let last = s.last_transition_seq().unwrap();
    assert_eq!(last, 3);

    let ids = |after: i64, limit: usize| -> Vec<String> {
        s.transitions_after(after, limit)
            .unwrap()
            .into_iter()
            .map(|t| t.entry_id)
            .collect()
    };
    assert_eq!(ids(0, 10), vec!["r1", "r2", "r3"], "oldest first");
    assert_eq!(ids(1, 10), vec!["r2", "r3"], "a cursor is not re-read");
    assert_eq!(ids(0, 2), vec!["r1", "r2"], "one pass reads what fits");
    assert!(ids(3, 10).is_empty(), "nothing after the last");
}

/// A move may only write the columns the queue names. A typo is a refusal, not SQL.
#[test]
fn a_move_cannot_write_a_column_outside_its_list() {
    let d = TempDir::new("cols");
    let s = Store::open(&d.db()).unwrap();
    s.enqueue_review(&review("r1", "/repo"), "test", 10)
        .unwrap();
    let bad = Move::new("x", "y").set("state", "approved");
    assert!(matches!(
        s.move_review("r1", ReviewState::Waiting, ReviewState::Blocked, &bad, 11),
        Err(StoreError::Refused(_))
    ));
}

/// The verdict and the hand-off are one transaction, and the merge row carries the head the
/// verdict judged (decision 6). On v23 the verdict was a word on a separate row with no sha,
/// and the queue landed whatever the branch was by then.
#[test]
fn an_approval_binds_the_reviewed_head_and_creates_the_merge_row_once() {
    let d = TempDir::new("approve");
    let s = Store::open(&d.db()).unwrap();
    s.enqueue_review(&review("r1", "/repo"), "test", 10)
        .unwrap();
    s.move_review(
        "r1",
        ReviewState::Waiting,
        ReviewState::Reviewing,
        &Move::new("d", "on it").set("owner", "d"),
        11,
    )
    .unwrap();
    let a = Approval {
        expect: ReviewState::Reviewing,
        expect_owner: Some("d".into()),
        reviewed_sha: "head1".into(),
        reviewed_base: "base1".into(),
        by: "reviewer:s-gk#t1".into(),
        reasons: vec!["fine".into()],
        files: vec!["a.rs".into()],
        commands: vec!["git diff base...head1".into()],
        why: "accepted".into(),
        merge_id: "m-r1".into(),
    };
    assert!(s.approve_review("r1", &a, 12).unwrap());
    assert!(
        !s.approve_review("r1", &a, 13).unwrap(),
        "a second verdict on an approved row moves nothing"
    );
    let r = s.review_row("r1").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Approved);
    assert_eq!(r.reviewed_sha.as_deref(), Some("head1"));
    assert_eq!(r.owner, "", "an approved row is nobody's");
    let m = s.merge_row("m-r1").unwrap().unwrap();
    assert_eq!(m.approved_sha, "head1");
    assert_eq!(m.state, MergeState::Queued);
    assert_eq!(m.review_id, "r1");
    assert_eq!(s.merge_rows(Some("/repo")).unwrap().len(), 1);

    // The branch moved after approval: the merge row ends `moved`, the review is waiting again,
    // with the new head - in one transaction.
    s.move_merge(
        "m-r1",
        MergeState::Queued,
        MergeState::Gating,
        &Move::new("d", "taking it").set("owner", "d"),
        14,
    )
    .unwrap();
    assert!(
        s.send_back_to_review("m-r1", "d", "head2", "d", "moved after approval", 15)
            .unwrap()
    );
    assert_eq!(
        s.merge_row("m-r1").unwrap().unwrap().state,
        MergeState::Moved
    );
    let r = s.review_row("r1").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Waiting);
    assert_eq!(r.head_sha, "head2");
    assert!(r.reviewed_sha.is_none() && r.verdict.is_none());
}

/// A store that never had the column: the v70 arm adds it, and every verdict already written reads as
/// "judged the diff the row named then" - NULL, which is what those verdicts were, since no writer of
/// that build ever named a base. The rewind is done the way the v23 archive test does it, by taking
/// the column out and putting the version behind it; `reviewed_base` is not this table's newest column,
/// so sqlite can drop it.
#[test]
fn a_v69_store_gains_the_column_and_a_verdict_written_before_it_reads_as_no_base() {
    let d = TempDir::new("v70");
    {
        let s = Store::open(&d.db()).unwrap();
        s.enqueue_review(&review("r1", "/repo"), "test", 10)
            .unwrap();
        s.move_review(
            "r1",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("d", "on it").set("owner", "d"),
            11,
        )
        .unwrap();
        // A verdict as a v69 build wrote it: the head bound, no base anywhere.
        assert!(
            s.approve_review(
                "r1",
                &Approval {
                    expect: ReviewState::Reviewing,
                    expect_owner: Some("d".into()),
                    reviewed_sha: "head1".into(),
                    reviewed_base: String::new(),
                    by: "reviewer:s-gk#t1".into(),
                    reasons: vec![],
                    files: vec![],
                    commands: vec![],
                    why: "accepted".into(),
                    merge_id: "m-r1".into(),
                },
                12,
            )
            .unwrap()
        );
        s.conn()
            .execute("ALTER TABLE review_queue DROP COLUMN reviewed_base", [])
            .unwrap();
        s.conn()
            .execute("UPDATE schema_version SET version = 69", [])
            .unwrap();
    }
    let s = Store::open(&d.db()).unwrap();
    assert_eq!(s.stored_schema_version().unwrap(), SCHEMA_VERSION);
    let r = s.review_row("r1").unwrap().unwrap();
    assert_eq!(
        r.reviewed_sha.as_deref(),
        Some("head1"),
        "its head survived"
    );
    assert_eq!(
        r.reviewed_base, None,
        "a verdict from before the column names no base, and is not read as naming the empty one"
    );

    // The arm made a column a write lands in.
    assert!(
        s.move_review(
            "r1",
            ReviewState::Approved,
            ReviewState::Approved,
            &Move::new("op", "re-stamped").set("reviewed_base", "the-merge-base"),
            13,
        )
        .unwrap()
    );
    assert_eq!(
        s.review_row("r1")
            .unwrap()
            .unwrap()
            .reviewed_base
            .as_deref(),
        Some("the-merge-base")
    );
}

/// A verdict is about a diff, and a diff has two ends: the base the reviewer was GIVEN lands beside
/// the head it judged, so a second opinion taken on another head reads as one rather than as the
/// same verdict said twice. An empty base is stored as NULL - "nobody handed this verdict a base" is
/// the absence of the fact, not the empty string - and every door that takes the verdict off the row
/// takes its base with it.
#[test]
fn a_verdict_records_the_base_it_was_given_beside_the_head_it_judged() {
    let d = TempDir::new("judged-base");
    let s = Store::open(&d.db()).unwrap();
    s.enqueue_review(&review("r1", "/repo"), "test", 10)
        .unwrap();
    let a = Approval {
        expect: ReviewState::Waiting,
        expect_owner: None,
        reviewed_sha: "head1".into(),
        // What `merge-base agent/r1 main` answered when the reviewer started, which is not the row's
        // `base_sha`: the branch was cut at `base` and the target has moved since.
        reviewed_base: "the-merge-base".into(),
        by: "reviewer:s-gk#t1".into(),
        reasons: vec!["fine".into()],
        files: vec![],
        commands: vec![],
        why: "accepted".into(),
        merge_id: "m-r1".into(),
    };
    assert!(s.approve_review("r1", &a, 11).unwrap());
    let r = s.review_row("r1").unwrap().unwrap();
    assert_eq!(r.reviewed_sha.as_deref(), Some("head1"));
    assert_eq!(r.reviewed_base.as_deref(), Some("the-merge-base"));
    assert_eq!(r.base_sha, "base", "the row's base is its birth fact");

    // Sent back for a head nobody judged: the verdict is off the row, so its base goes with it. A
    // waiting row that still named a base would be claiming a diff it is not holding.
    s.move_merge(
        "m-r1",
        MergeState::Queued,
        MergeState::Gating,
        &Move::new("d", "taking it").set("owner", "d"),
        14,
    )
    .unwrap();
    assert!(
        s.send_back_to_review("m-r1", "d", "head2", "d", "moved after approval", 15)
            .unwrap()
    );
    let r = s.review_row("r1").unwrap().unwrap();
    assert!(r.reviewed_sha.is_none());
    assert!(r.reviewed_base.is_none(), "a waiting row names no base");

    // A verdict with no base behind it (a person approving over one) is the ABSENCE of the fact, so
    // it reads back as none rather than as the empty string.
    assert!(
        s.approve_review(
            "r1",
            &Approval {
                reviewed_sha: "head2".into(),
                reviewed_base: String::new(),
                merge_id: "m-r1-2".into(),
                ..a.clone()
            },
            16,
        )
        .unwrap()
    );
    assert_eq!(s.review_row("r1").unwrap().unwrap().reviewed_base, None);

    // And the other door that returns a row to review clears it too.
    assert!(
        s.review_again("r1", "head3", "d", "the branch moved again", 17)
            .unwrap()
    );
    assert_eq!(s.review_row("r1").unwrap().unwrap().reviewed_base, None);
}

/// The two moves a door makes when a branch is not the one that was judged, each in one
/// transaction: an approval CARRIED to a new head of the same change (a rebase, so the verdict
/// stands and a fresh landing is born), and a row sent back to review at the head nobody approved
/// (with the landing it had in line ending `moved` beside it).
#[test]
fn an_approval_carries_to_a_rebased_head_and_a_move_back_ends_the_landing() {
    let d = TempDir::new("carry");
    let s = Store::open(&d.db()).unwrap();
    s.enqueue_review(&review("r1", "/repo"), "test", 10)
        .unwrap();
    let a = Approval {
        expect: ReviewState::Waiting,
        expect_owner: None,
        reviewed_sha: "head1".into(),
        // The base the verdict was given, which is not the row's `base_sha`: the branch was cut
        // from `base1` and the target has moved since.
        reviewed_base: "base-merge".into(),
        by: "reviewer:s-gk#t1".into(),
        reasons: vec!["fine".into()],
        files: vec![],
        commands: vec![],
        why: "accepted".into(),
        merge_id: "m-r1".into(),
    };
    assert!(s.approve_review("r1", &a, 11).unwrap());

    // The head it remembers is the only one it carries, and a row that is not approved is not
    // this door's business at all - a second writer must not move a row another door moved.
    assert!(
        !s.carry_approval("r1", "somebody-else", "head2", "op", "carried", 12)
            .unwrap()
    );
    assert!(
        !s.review_again("nobody", "head2", "op", "moved", 12)
            .unwrap()
    );
    assert_eq!(s.merge_rows(Some("/repo")).unwrap().len(), 1);

    assert!(
        s.carry_approval("r1", "head1", "head2", "op", "carried to the rebase", 13)
            .unwrap()
    );
    let r = s.review_row("r1").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Approved, "the verdict stands");
    assert_eq!(r.head_sha, "head2");
    assert_eq!(r.reviewed_sha.as_deref(), Some("head2"));
    let landings = s.merge_rows(Some("/repo")).unwrap();
    assert_eq!(
        landings.len(),
        2,
        "the born one beside `m-r1`: {landings:?}"
    );
    let fresh = landings
        .iter()
        .find(|m| m.approved_sha == "head2")
        .unwrap_or_else(|| panic!("a landing at the new head: {landings:?}"));
    assert_eq!(fresh.state, MergeState::Queued);
    assert_eq!(fresh.review_id, "r1");
    assert_eq!(fresh.approved_by, "op");
    // The id is the store's own, and one landing is one id - the row this test then reads back.
    let born_id = fresh.id.clone();
    assert!(born_id.starts_with("m-r1-"), "{born_id}");
    assert_ne!(born_id, "m-r1");

    // The same carry asked a second time (two doors on one branch, or a retry inside a
    // millisecond) is `false` rather than a second landing at the head already in line.
    assert!(
        !s.carry_approval("r1", "head2", "head2", "op", "carried again", 13)
            .unwrap()
    );
    assert_eq!(s.merge_rows(Some("/repo")).unwrap().len(), 2);

    // A commit nobody judged: the row waits again at the new head, and the landing it had in line
    // ends `moved` in the same transaction - the branch is in one queue at every instant.
    assert!(
        s.review_again("r1", "head3", "op", "the change is not the one judged", 14)
            .unwrap()
    );
    assert_eq!(
        s.merge_row(&born_id).unwrap().unwrap().state,
        MergeState::Moved
    );
    let r = s.review_row("r1").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Waiting);
    assert_eq!(r.head_sha, "head3");
    assert!(r.reviewed_sha.is_none() && r.verdict.is_none() && r.verdict_by.is_none());
    let last = s.transitions("merge", &born_id).unwrap();
    assert_eq!(last.last().unwrap().to_state, "moved");
}

/// One owner per repository, by compare-and-swap; a live holder is never displaced; an
/// expired one is, and the claimant is told whom it replaced (requirement 1). On v23 every
/// daemon started a queue and nothing said which one served a row.
#[test]
fn the_lease_is_held_by_one_daemon_and_taken_over_only_when_its_heartbeat_expires() {
    let d = TempDir::new("lease");
    // Two daemons are two CONNECTIONS - `Store::open` would hand `b` the connection `a` is
    // holding, and the compare-and-swap would be one daemon talking to itself.
    let a = Store::open_private(&d.db()).unwrap();
    let b = Store::open_private(&d.db()).unwrap();
    let ttl = 60_000;
    assert_eq!(
        a.acquire_queue_lease("/repo", &claim("A"), 1_000, ttl)
            .unwrap(),
        LeaseOutcome::Held { previous: None }
    );
    match b
        .acquire_queue_lease("/repo", &claim("B"), 2_000, ttl)
        .unwrap()
    {
        LeaseOutcome::HeldBy(l) => assert_eq!(l.owner, "A"),
        other => panic!("a live lease was displaced: {other:?}"),
    }
    // Another repository is another lease.
    assert_eq!(
        b.acquire_queue_lease("/other", &claim("B"), 2_000, ttl)
            .unwrap(),
        LeaseOutcome::Held { previous: None }
    );
    assert!(a.heartbeat_queue_lease("/repo", "A", 30_000).unwrap());
    // A's heartbeat stops; past the ttl, B takes it, and learns it was A's.
    match b
        .acquire_queue_lease("/repo", &claim("B"), 30_000 + ttl + 1, ttl)
        .unwrap()
    {
        LeaseOutcome::Held {
            previous: Some(prev),
        } => assert_eq!(prev.owner, "A"),
        other => panic!("an expired lease was not taken over: {other:?}"),
    }
    assert!(
        !a.heartbeat_queue_lease("/repo", "A", 100_000).unwrap(),
        "the old owner learns at its next heartbeat that it is not the owner"
    );
    assert!(b.release_queue_lease("/repo", "B", 100_001).unwrap());
    assert!(
        a.queue_leases()
            .unwrap()
            .iter()
            .all(|l| l.repository != "/repo")
    );
}

/// A lease nobody will claim can still be given up, and only while it is still expired - the
/// supervisor's sweep. `acquire`'s takeover needs a claimant, and rows from daemons dead for weeks
/// on repositories nobody serves had none. A holder that beat in between is left alone.
#[test]
fn a_stale_lease_is_released_with_its_history_and_never_after_a_heartbeat() {
    let d = TempDir::new("release-stale");
    let s = Store::open(&d.db()).unwrap();
    assert!(matches!(
        s.acquire_queue_lease("/letim", &claim("A"), 1_000, 60_000)
            .unwrap(),
        LeaseOutcome::Held { .. }
    ));
    // A heartbeat AFTER the cutoff the sweep worked from: nothing is deleted.
    assert!(s.heartbeat_queue_lease("/letim", "A", 50_000).unwrap());
    assert!(
        !s.release_stale_lease("/letim", "A", "sweep", "gone", 40_000, 90_000)
            .unwrap(),
        "the row moved on: a sweep cannot delete a lease that has been renewed"
    );
    assert!(
        s.release_stale_lease(
            "/letim",
            "A",
            "sweep",
            "its heartbeat was 600 s old and pid 42 is not running on box",
            80_000,
            90_000
        )
        .unwrap()
    );
    assert!(s.queue_leases().unwrap().is_empty());
    let moves = s.transitions("lease", "/letim").unwrap();
    let last = moves.last().expect("the release is in the history");
    assert_eq!(last.to_state, "released");
    assert_eq!(last.from_state.as_deref(), Some("A"));
    assert_eq!(last.by, "sweep");
    assert!(last.why.contains("600 s old"), "{}", last.why);
}

/// A daemon whose build the store has moved past never takes a lease - the schema is read live, in
/// the claim's own transaction. What "moved past" means is the READER FLOOR, not the version: an
/// additive bump keeps the lease, a raised floor takes it away.
#[test]
fn a_store_the_queue_has_moved_past_grants_no_lease_and_stops_a_heartbeat() {
    let d = TempDir::new("schema");
    let s = Store::open(&d.db()).unwrap();
    assert!(matches!(
        s.acquire_queue_lease("/repo", &claim("A"), 1, 60_000)
            .unwrap(),
        LeaseOutcome::Held { .. }
    ));

    // An additive migration by a newer build: the version moves, the floor does not.
    s.conn()
        .execute(
            "UPDATE schema_version SET version = ?1",
            params![SCHEMA_VERSION + 1],
        )
        .unwrap();
    assert!(
        matches!(
            s.acquire_queue_lease("/repo", &claim("A"), 2, 60_000)
                .unwrap(),
            LeaseOutcome::Held { .. }
        ),
        "a version above this build's that only added things is still this build's to serve"
    );
    assert!(s.heartbeat_queue_lease("/repo", "A", 3).unwrap());

    // A breaking one: the version moves AND the floor moves past this build.
    s.conn()
        .execute(
            "UPDATE schema_reader_floor SET min_reader = ?1 WHERE only_row = 1",
            params![SCHEMA_VERSION + 1],
        )
        .unwrap();
    assert_eq!(
        s.acquire_queue_lease("/repo", &claim("A"), 4, 60_000)
            .unwrap(),
        LeaseOutcome::WrongSchema {
            store: SCHEMA_VERSION + 1,
            mine: SCHEMA_VERSION
        }
    );
    assert!(!s.heartbeat_queue_lease("/repo", "A", 5).unwrap());
}

/// Recovery touches only this repository's rows, and only those another owner held - on v23
/// `recover` turned EVERY `taken` row in the store `stale`, including another daemon's live one.
#[test]
fn recovery_moves_only_the_rows_a_gone_owner_held_in_this_repository() {
    let d = TempDir::new("recover");
    let s = Store::open(&d.db()).unwrap();
    for (id, repo, owner) in [
        ("r-gone", "/repo", "A"),
        ("r-mine", "/repo", "B"),
        ("r-other-repo", "/other", "A"),
    ] {
        s.enqueue_review(&review(id, repo), "t", 1).unwrap();
        s.move_review(
            id,
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new(owner, "on it").set("owner", owner),
            2,
        )
        .unwrap();
    }
    assert_eq!(s.recover_queue("/repo", "B", 3, 60_000).unwrap(), 1);
    assert_eq!(
        s.review_row("r-gone").unwrap().unwrap().state,
        ReviewState::Waiting
    );
    assert_eq!(
        s.review_row("r-mine").unwrap().unwrap().state,
        ReviewState::Reviewing
    );
    assert_eq!(
        s.review_row("r-other-repo").unwrap().unwrap().state,
        ReviewState::Reviewing,
        "another repository's row is another lease's business"
    );
}

/// The target's health records a move only when the state changes.
#[test]
fn the_targets_health_is_one_row_and_its_changes_are_history() {
    let d = TempDir::new("health");
    let s = Store::open(&d.db()).unwrap();
    let h = |state, sha: &str, at| TargetHealth {
        repository: "/repo".into(),
        target: "main".into(),
        sha: sha.into(),
        state,
        checked_ms: at,
        evidence: "gate".into(),
        gate_steps: vec![],
    };
    s.set_target_health(&h(HealthState::Green, "a", 1), "d")
        .unwrap();
    s.set_target_health(&h(HealthState::Green, "b", 2), "d")
        .unwrap();
    s.set_target_health(&h(HealthState::Red, "c", 3), "d")
        .unwrap();
    assert_eq!(s.target_health("/repo", "main").unwrap().unwrap().sha, "c");
    let t = s.transitions("target", "main").unwrap();
    assert_eq!(t.len(), 2, "green, then red: two changes, three writes");
    assert_eq!(t[1].to_state, "red");
}

/// The v23 queue's DDL, as the build before this one wrote it.
const V23_QUEUE: &str = "
CREATE TABLE merge_queue (
    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, branch TEXT NOT NULL, base_sha TEXT NOT NULL,
    priority TEXT NOT NULL, needs_json TEXT NOT NULL, state TEXT NOT NULL,
    brief TEXT NOT NULL DEFAULT '', evidence TEXT NOT NULL, created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL, worktree TEXT, landed_sha TEXT,
    gate_steps_json TEXT NOT NULL DEFAULT '[]');
CREATE INDEX merge_queue_state_idx ON merge_queue (state, priority, created_ms);
CREATE TABLE merge_review (
    entry_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, branch TEXT NOT NULL,
    base_sha TEXT NOT NULL, asked_ms INTEGER NOT NULL, answered_ms INTEGER, decision TEXT,
    attempts INTEGER NOT NULL DEFAULT 0, failed_ms INTEGER, failure TEXT NOT NULL DEFAULT '',
    reasons_json TEXT NOT NULL DEFAULT '[]', files_json TEXT NOT NULL DEFAULT '[]',
    commands_json TEXT NOT NULL DEFAULT '[]');
";

/// Decision 13, as a migration - every v23 row archived, nothing deleted; the waiting, taken and
/// stale rows carried forward as reviews; the waiting row whose review said `reject` not carried;
/// and an OLD daemon's own write to `merge_queue` refused by the new table's shape.
#[test]
fn a_v23_store_is_archived_whole_and_its_waiting_rows_go_to_review() {
    let d = TempDir::new("v23");
    {
        let s = Store::open(&d.db()).unwrap();
        // Make the store look like v23: the new tables out, the old ones in.
        s.conn()
            .execute_batch(
                "DROP TABLE merge_queue; DROP TABLE review_queue; DROP TABLE queue_transition;
                 DROP TABLE queue_lease; DROP TABLE target_health;",
            )
            .unwrap();
        s.conn().execute_batch(V23_QUEUE).unwrap();
        for (id, state) in [
            ("a-pass-reads-one-row", "waiting"),
            ("queue-spin", "waiting"),
            ("group-the-queue-messages", "stale"),
            ("taken-one", "taken"),
            ("thinking-merge", "landed"),
            ("pg-noop-x", "failed"),
            ("conflicted", "conflict"),
            ("vetoed-one", "vetoed"),
        ] {
            s.conn()
                .execute(
                    "INSERT INTO merge_queue (id, session_id, branch, base_sha, priority, needs_json,
                        state, brief, evidence, created_ms, updated_ms, worktree)
                     VALUES (?1, 's-child', ?2, 'b', 'subagent', '[]', ?3, 'ask', 'why', 1, 1, '/wt')",
                    params![id, format!("agent/{id}"), state],
                )
                .unwrap();
        }
        s.conn()
            .execute(
                "INSERT INTO merge_review (entry_id, session_id, branch, base_sha, asked_ms,
                    answered_ms, decision) VALUES ('queue-spin', 's-gk', 'agent/queue-spin', 'b', 1, 2, 'reject')",
                [],
            )
            .unwrap();
        s.conn()
            .execute("UPDATE schema_version SET version = 23", [])
            .unwrap();
    }
    let s = Store::open(&d.db()).unwrap();
    assert_eq!(s.stored_schema_version().unwrap(), SCHEMA_VERSION);
    let archived = s.archived_v23_queue().unwrap();
    assert_eq!(archived.len(), 8, "every v23 row is kept");
    let carried: Vec<String> = s
        .review_rows(None)
        .unwrap()
        .into_iter()
        .map(|r| {
            assert_eq!(r.state, ReviewState::Waiting);
            assert_eq!(r.repository, "", "a git fact the daemon resolves");
            r.id
        })
        .collect();
    assert_eq!(
        carried,
        vec![
            "a-pass-reads-one-row".to_string(),
            "group-the-queue-messages".to_string(),
            "taken-one".to_string()
        ]
    );
    assert!(s.merge_rows(None).unwrap().is_empty());
    // An old build's own write: the column list of v23 against the table of v24.
    assert!(
        s.conn()
            .execute(
                "INSERT INTO merge_queue (id, session_id, branch, base_sha, priority, needs_json,
                    state, brief, evidence, created_ms, updated_ms)
                 VALUES ('x', 's', 'b', 'b', 'subagent', '[]', 'waiting', '', '', 1, 1)",
                [],
            )
            .is_err(),
        "a daemon of the old build cannot write the new merge queue"
    );
    assert!(
        s.conn()
            .prepare("SELECT needs_json FROM merge_queue")
            .is_err(),
        "nor read it"
    );
    // Opening again carries nothing twice.
    drop(s);
    let s = Store::open(&d.db()).unwrap();
    assert_eq!(s.review_rows(None).unwrap().len(), 3);
}

/// A Claude reviewer's row holds two facts with two lifetimes: the conversation a re-review
/// resumes, which outlives a run, and the run in flight, which must not survive one. A write that
/// NULLs the handle keeps the conversation, which is the whole reason they share a row.
#[test]
fn a_claude_reviews_conversation_outlives_its_run_and_a_second_head_resumes_it() {
    let d = TempDir::new("claude");
    let s = Store::open(&d.db()).unwrap();
    assert_eq!(s.claude_review("r1").unwrap(), None, "no row before a run");
    // Started: no session id yet, the run is in flight.
    s.put_claude_review("r1", "/repo", "agent/r1", None, Some("claude-r1-1"), 10)
        .unwrap();
    let run = s.claude_review("r1").unwrap().expect("the run's row");
    assert_eq!(run.handle.as_deref(), Some("claude-r1-1"));
    assert_eq!(run.session_id, None);
    assert_eq!(run.branch, "agent/r1");
    // Finished: the conversation is kept, the handle is gone.
    s.put_claude_review("r1", "/repo", "agent/r1", Some("cc-7"), None, 20)
        .unwrap();
    let done = s.claude_review("r1").unwrap().expect("the conversation");
    assert_eq!(done.session_id.as_deref(), Some("cc-7"));
    assert_eq!(done.handle, None, "no run is using it any more");
    // The next head starts a run with no session id of its own: the conversation stays.
    s.put_claude_review("r1", "/repo", "agent/r1", None, Some("claude-r1-2"), 30)
        .unwrap();
    let again = s.claude_review("r1").unwrap().expect("still one row");
    assert_eq!(
        again.session_id.as_deref(),
        Some("cc-7"),
        "a start cannot erase the conversation it is about to resume"
    );
    assert_eq!(again.handle.as_deref(), Some("claude-r1-2"));
    assert_eq!(s.stored_schema_version().unwrap(), SCHEMA_VERSION);
}

/// The gate a repository is running is ONE published row: a second start replaces it (a dead worker's
/// row must not outlive the run), a step is written only for the run it belongs to, a stop names a
/// run, and the verdict's application takes the row away.
#[test]
fn the_running_gate_is_one_row_and_a_stop_is_bound_to_one_run() {
    let d = TempDir::new("live");
    let s = Store::open(&d.db()).unwrap();
    assert_eq!(s.live_gate("/repo").unwrap(), None, "nothing runs yet");
    let gate = |run: &str, sha: &str| LiveGate {
        repository: "/repo".into(),
        run_id: run.into(),
        kind: "land".into(),
        target: "main".into(),
        entry: "m-1".into(),
        sha: sha.into(),
        host: "lab2x1".into(),
        dir: "/build/gate/repo-1f/target".into(),
        step: 0,
        of_step: 0,
        command: String::new(),
        step_ms: 0,
        started_ms: 100,
        stop_by: String::new(),
        stop_why: String::new(),
        owner: String::new(),
        owner_pid: 0,
        owner_host: String::new(),
        pid: 0,
    };
    s.gate_began(&gate("run-1", "aaa")).unwrap();
    let live = s.live_gate("/repo").unwrap().expect("the row");
    assert_eq!(live.kind, "land");
    assert_eq!(live.entries(), vec!["m-1"]);
    assert!(!live.stopping());
    s.gate_step_at("/repo", "run-1", 2, 4, "cargo test --workspace", 500)
        .unwrap();
    let live = s.live_gate("/repo").unwrap().unwrap();
    assert_eq!((live.step, live.of_step), (2, 4));
    assert_eq!(live.command, "cargo test --workspace");
    assert!(!live.stopping(), "a step is not a stop");
    // A stop is that run's, so a request for a run that has gone is refused rather than applied to
    // whatever runs next.
    assert!(
        !s.ask_gate_stop("/repo", "run-0", "agent:s-1", "stale")
            .unwrap(),
        "no such run"
    );
    assert!(
        s.ask_gate_stop("/repo", "run-1", "agent:s-1", "the build thrashes")
            .unwrap()
    );
    let live = s.live_gate("/repo").unwrap().unwrap();
    assert!(live.stopping());
    assert_eq!(live.stop_by, "agent:s-1");
    assert_eq!(live.stop_why, "the build thrashes");
    // A second start takes the row whole: the stop was about the run that ended.
    s.gate_began(&gate("run-2", "bbb")).unwrap();
    let live = s.live_gate("/repo").unwrap().unwrap();
    assert_eq!(live.run_id, "run-2");
    assert!(!live.stopping(), "the next run does not inherit a stop");
    assert_eq!(live.step, 0, "nor the step the old one was on");
    // And a finished run's row is gone, without taking the next one with it.
    s.gate_ended("/repo", "run-1").unwrap();
    assert_eq!(s.live_gate("/repo").unwrap().unwrap().run_id, "run-2");
    s.gate_ended("/repo", "run-2").unwrap();
    assert_eq!(s.live_gate("/repo").unwrap(), None);
}

/// R566: the daemon that next claims the lease reaps a dead gate_live row at once and records the
/// death in queue_transition.
#[test]
fn a_lease_claim_reaps_a_dead_gate_row_and_records_its_death() {
    let d = TempDir::new("reap-dead-gate");
    let s = Store::open(&d.db()).unwrap();
    s.gate_began(&LiveGate {
        repository: "/repo".into(),
        run_id: "run-dead".into(),
        kind: "target".into(),
        target: "main".into(),
        entry: String::new(),
        sha: "a16b138d0365".into(),
        host: "local".into(),
        dir: "/build/gate/repo-1f/target".into(),
        step: 4,
        of_step: 7,
        command: "cargo nextest run".into(),
        step_ms: 1,
        started_ms: 100,
        stop_by: String::new(),
        stop_why: String::new(),
        owner: "lab2x1/631936/0".into(),
        owner_pid: 631_936,
        owner_host: "lab2x1".into(),
        pid: 0,
    })
    .unwrap();
    let me = LeaseClaim {
        owner: "lab2x1/777/9".into(),
        pid: 777,
        host: "lab2x1".into(),
        build: "test".into(),
    };
    assert!(matches!(
        s.acquire_queue_lease("/repo", &me, 1_000, 90_000).unwrap(),
        LeaseOutcome::Held { .. }
    ));
    assert_eq!(
        s.live_gate("/repo").unwrap(),
        None,
        "the dead row is reaped"
    );
    let moves = s.transitions("gate", "run-dead").unwrap();
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0].to_state, "died");
    assert!(
        moves[0]
            .why
            .contains("the gate at a16b138d0365 died at step 4 (its daemon is gone)"),
        "{}",
        moves[0].why
    );
}
