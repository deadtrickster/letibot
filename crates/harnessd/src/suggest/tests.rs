//! The engine over fixtures: the four sources, the rank, the brief and the model rule
//! (`docs/suggest-next.md`). Every input here is a fact the box already keeps, written by hand,
//! so an assertion is about the reading and not about a daemon's life.

use std::path::{Path, PathBuf};

use letibot_sessionlog::event::Suggestion;
use letibot_tokencore::store::{
    Approval, Archived, HealthState, MergeGateOutcome, MergeGateStep, MergePriority, MergeState,
    Move, NewReview, ReviewKind, ReviewState, SessionRecord, Store, TargetHealth, TodoBy,
    TodoCondition, TodoItem, TodoNeed, TodoStatus,
};

use super::{SuggestFacts, gap_dirs_from, suggestions};

/// The clock the fixtures are cut against: a fixed `now` makes every `age_ms` an exact number.
const NOW: u64 = 1_800_000_000_000;
const HOUR: u64 = 3_600_000;

/// The sha a red target is filed at, and the seven characters an id carries of it.
const SHA: &str = "ccccccc";

fn facts<'a>(store: &'a Store, live: &'a [String], roots: &'a [PathBuf]) -> SuggestFacts<'a> {
    SuggestFacts {
        store,
        live,
        roots,
        gap_dirs: &[],
        now_ms: NOW,
        n: 5,
        model_default: "glm/glm-5.4",
        model_heavy: None,
    }
}

fn ids(got: &[Suggestion]) -> Vec<&str> {
    got.iter().map(|s| s.id.as_str()).collect()
}

fn one(got: &[Suggestion], id: &str) -> Suggestion {
    got.iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| panic!("`{id}` was not offered: {:?}", ids(got)))
        .clone()
}

/// A session whose last activity was `ago` ago. `StoredSession::last_activity_ms` falls back to
/// `created_at` for a session with no rows, so the age is set by moving the creation time.
fn session(store: &Store, id: &str, ago: u64) {
    store
        .put_session(&SessionRecord {
            id: id.into(),
            title: Some(id.to_string()),
            model_id: "glm/glm-5.4".into(),
            dialect_sha: "d".into(),
            workspace_root: "/w".into(),
            owner: "dead".into(),
            role: None,
            approvers: vec![],
            parent_session_id: None,
        })
        .expect("the session row");
    store
        .connection()
        .execute(
            "UPDATE session SET created_at = ?1 WHERE id = ?2",
            (NOW.saturating_sub(ago) as i64, id),
        )
        .expect("the age");
}

fn row(content: &str, status: TodoStatus) -> TodoItem {
    TodoItem {
        content: content.into(),
        status,
        by: TodoBy::Model,
        when: None,
        needs: vec![],
    }
}

/// The row waits for another row on the same board, by its exact words.
fn waits_on(mut item: TodoItem, content: &str) -> TodoItem {
    item.needs.push(TodoNeed::Row {
        content: content.into(),
    });
    item
}

/// The row waits for a CHILD session.
fn waits_for_child(mut item: TodoItem, id: &str) -> TodoItem {
    item.needs.push(TodoNeed::Child { id: id.into() });
    item
}

/// The row waits UNTIL a job ends: a `when`, not a `needs`.
fn waits_until_job(mut item: TodoItem, handle: &str) -> TodoItem {
    item.when = Some(TodoCondition::Job {
        handle: handle.into(),
    });
    item
}

fn board(store: &Store, id: &str, rows: &[TodoItem]) {
    store.put_todos(id, rows).expect("the board");
}

/// The step a red gate leaves behind: one command and the tail that says why.
fn gate_steps() -> Vec<MergeGateStep> {
    vec![MergeGateStep {
        command: "cargo test -p letibot-tui".into(),
        outcome: MergeGateOutcome::Failed,
        output: "assertion failed: the pane is 80 wide".into(),
        started_ms: NOW - HOUR,
        elapsed_ms: 1_000,
    }]
}

/// One merge row that reached `state`, authored by `author`, with the gate's failing step on it.
fn merge_row(
    store: &Store,
    review_id: &str,
    merge_id: &str,
    repo: &str,
    branch: &str,
    author: &str,
    state: MergeState,
    at: u64,
) {
    store
        .enqueue_review(
            &NewReview {
                id: review_id.into(),
                repository: repo.into(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: author.into(),
                branch: branch.into(),
                worktree: None,
                base_sha: "a".repeat(40),
                head_sha: "b".repeat(40),
                brief: "the work".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: "enqueued".into(),
            },
            "test",
            at,
        )
        .expect("the review row");
    store
        .move_review(
            review_id,
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("test", "claimed"),
            at,
        )
        .expect("the claim");
    store
        .approve_review(
            review_id,
            &Approval {
                expect: ReviewState::Reviewing,
                expect_owner: None,
                reviewed_sha: "b".repeat(40),
                reviewed_base: String::new(),
                by: "reviewer:sub-1".into(),
                reasons: vec![],
                files: vec![],
                commands: vec![],
                why: "accepted".into(),
                merge_id: merge_id.into(),
            },
            at,
        )
        .expect("the merge row");
    if state != MergeState::Queued {
        store
            .move_merge(
                merge_id,
                MergeState::Queued,
                state,
                &Move::new("test", "the gate said no").set(
                    "gate_steps_json",
                    serde_json::to_string(&gate_steps()).expect("the steps"),
                ),
                at,
            )
            .expect("the move");
    }
}

fn red_target(store: &Store, repo: &str, ago: u64) {
    store
        .set_target_health(
            &TargetHealth {
                repository: repo.into(),
                target: "main".into(),
                sha: "c".repeat(40),
                state: HealthState::Red,
                checked_ms: NOW - ago,
                evidence: "the gate was red at the tip".into(),
                gate_steps: gate_steps(),
            },
            "test",
        )
        .expect("the health row");
}

/// A workspace root with the files a read looks at, and the same directory removed at the end.
struct Root {
    dir: PathBuf,
}

impl Root {
    fn new(tag: &str, files: &[(&str, &str)]) -> Root {
        let dir = letibot_sessionlog::testing::scratch(&format!("suggest-{tag}"));
        std::fs::create_dir_all(&dir).expect("the root");
        for (name, body) in files {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("the parent");
            }
            std::fs::write(&path, body).expect("the file");
        }
        Root { dir }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A box with no facts has nothing to offer, which is an answer and not an error.
#[test]
fn a_box_with_no_facts_offers_nothing() {
    let store = Store::open_in_memory().expect("a store");
    let got = suggestions(&facts(&store, &[], &[]));
    assert!(got.is_empty(), "nothing to read, nothing to offer: {got:?}");
}

/// Source 1: an open row waiting on nothing, on a board nobody is working. A live session works
/// its own board; a row with a `needs` edge or a `when` is not ready; a finished row is not open.
#[test]
fn an_open_row_on_a_gone_session_is_offered_and_a_blocked_or_live_one_is_not() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", 2 * HOUR);
    session(&store, "s-live", HOUR);
    board(
        &store,
        "s-gone",
        &[
            row("fix the flake in the pane", TodoStatus::Pending),
            waits_on(
                row("wait for the other row", TodoStatus::Pending),
                "fix the flake in the pane",
            ),
            waits_until_job(row("when the job ends", TodoStatus::InProgress), "j7"),
            row("already done", TodoStatus::Completed),
            row("set aside by the operator", TodoStatus::Postponed),
        ],
    );
    board(
        &store,
        "s-live",
        &[row("a live session's own work", TodoStatus::Pending)],
    );

    let live = vec!["s-live".to_string()];
    let got = suggestions(&facts(&store, &live, &[]));

    assert_eq!(
        ids(&got),
        vec!["board:s-gone#fix-the-flake-in-the-pane"],
        "one ready row on one gone board"
    );
    let s = &got[0];
    assert_eq!(s.source, "board");
    assert_eq!(s.title, "fix the flake in the pane");
    assert_eq!(s.age_ms, 2 * HOUR, "aged from the session's last activity");
    assert!(s.brief.contains("s-gone"), "which board: {}", s.brief);
    assert!(
        s.brief.contains("fix the flake in the pane"),
        "the row's own words: {}",
        s.brief
    );
}

/// The rank's first key: how many OPEN rows on the same board name this row in their `needs`. A
/// completed row stopped waiting and does not count.
#[test]
fn a_row_more_rows_wait_on_is_offered_first() {
    let store = Store::open_in_memory().expect("a store");
    // The unblocked row is OLDER and still loses: blocks is the first key, age the second.
    session(&store, "s-old", 10 * HOUR);
    session(&store, "s-new", HOUR);
    board(
        &store,
        "s-old",
        &[row("an old unclaimed row", TodoStatus::Pending)],
    );
    board(
        &store,
        "s-new",
        &[
            row("the thing three rows wait on", TodoStatus::Pending),
            waits_on(
                row("a", TodoStatus::Pending),
                "the thing three rows wait on",
            ),
            waits_on(
                row("b", TodoStatus::Pending),
                "the thing three rows wait on",
            ),
            waits_on(
                row("c", TodoStatus::InProgress),
                "the thing three rows wait on",
            ),
            waits_on(
                row("d", TodoStatus::Completed),
                "the thing three rows wait on",
            ),
        ],
    );

    let got = suggestions(&facts(&store, &[], &[]));
    assert_eq!(got.len(), 2, "{:?}", ids(&got));
    assert_eq!(got[0].blocks, 3, "three open rows wait on it");
    assert_id(&got[0], "board:s-new#the-thing-three-rows-wait-on");
    assert_eq!(got[1].blocks, 0);
    assert_id(&got[1], "board:s-old#an-old-unclaimed-row");
}

fn assert_id(s: &Suggestion, id: &str) {
    assert_eq!(s.id, id, "the offer was {s:?}");
}

/// Source 2: the repo's own queue. A `[ ]` row and a plain `- R<n>` INDEX bullet are open; `[x]`,
/// `[~]` and `[!]` are not. A row another open row cites by its `R<n>` id is blocked by it.
#[test]
fn an_open_todo_row_is_offered_and_its_citing_rows_are_its_blocks() {
    let root = Root::new(
        "todo",
        &[(
            "TODO.md",
            concat!(
                "# TODO\n\n",
                "## Code work\n\n",
                "- [ ] R10 the pane is wrong at 80 columns\n",
                "- R12 the reflow gate needs R10 first\n",
                "- [x] R11 built already\n",
                "- [~] R13 in flight on a branch\n",
                "- [!] R14 parked\n",
                "  - [ ] R15 an indented row under another\n",
            ),
        )],
    );

    let roots = vec![root.dir.clone()];
    let got = suggestions(&facts(
        &Store::open_in_memory().expect("a store"),
        &[],
        &roots,
    ));

    assert!(
        ids(&got).contains(&"todo:TODO.md#R10"),
        "the checkbox row is open: {:?}",
        ids(&got)
    );
    assert!(
        ids(&got).contains(&"todo:TODO.md#R12"),
        "the INDEX bullet is open too: {:?}",
        ids(&got)
    );
    for closed in ["R11", "R13", "R14", "R15"] {
        assert!(
            !ids(&got).iter().any(|i| i.ends_with(closed)),
            "`{closed}` is not an open row: {:?}",
            ids(&got)
        );
    }
    let r10 = one(&got, "todo:TODO.md#R10");
    assert_eq!(r10.source, "todo");
    assert_eq!(r10.blocks, 1, "R12 cites R10: {r10:?}");
    assert!(
        r10.brief.contains("TODO.md"),
        "where the row lives: {}",
        r10.brief
    );
    assert!(
        r10.brief.contains("the pane is wrong at 80 columns"),
        "the row's own words: {}",
        r10.brief
    );
    // The age is the file's own: written a moment ago, so it has stood almost no time.
    assert!(r10.age_ms < 60_000, "file mtime: {}", r10.age_ms);
}

/// `docs/TODO*.md` joins `TODO.md`: the same reader, the same rules, one more file. A doc that is
/// not a TODO file is not read.
#[test]
fn a_row_in_docs_todo_is_offered_too() {
    let root = Root::new(
        "docs-todo",
        &[
            ("TODO.md", "- [ ] R20 the one in the root file\n"),
            ("docs/TODO-remote.md", "- [ ] R21 the one in docs\n"),
            ("docs/notes.md", "- [ ] R22 not a TODO file\n"),
        ],
    );
    let roots = vec![root.dir.clone()];
    let got = suggestions(&facts(
        &Store::open_in_memory().expect("a store"),
        &[],
        &roots,
    ));
    assert!(ids(&got).contains(&"todo:TODO.md#R20"), "{:?}", ids(&got));
    assert!(
        ids(&got).contains(&"todo:docs/TODO-remote.md#R21"),
        "docs/TODO-remote.md is read, named by its path in the root: {:?}",
        ids(&got)
    );
    assert!(
        !ids(&got).iter().any(|i| i.ends_with("#R22")),
        "a doc that is not a TODO file is not read: {:?}",
        ids(&got)
    );
}

/// Source 3: a red target is an emergency, and every open merge row lands behind its fix, so it
/// carries their count. The brief names the failing step's command and the tail the queue stored.
#[test]
fn a_red_target_is_offered_with_the_rows_stuck_behind_it() {
    let store = Store::open_in_memory().expect("a store");
    red_target(&store, "/repo", 3 * HOUR);
    merge_row(
        &store,
        "r-1",
        "m-1",
        "/repo",
        "pk/one",
        "s-gone",
        MergeState::Queued,
        NOW,
    );
    merge_row(
        &store,
        "r-2",
        "m-2",
        "/repo",
        "pk/two",
        "s-gone",
        MergeState::Gating,
        NOW,
    );
    // A landed row is not waiting, and another repository's rows are not this one's business.
    merge_row(
        &store,
        "r-3",
        "m-3",
        "/repo",
        "pk/three",
        "s-gone",
        MergeState::Landed,
        NOW,
    );
    merge_row(
        &store,
        "r-4",
        "m-4",
        "/other",
        "pk/four",
        "s-gone",
        MergeState::Queued,
        NOW,
    );

    let got = suggestions(&facts(&store, &[], &[]));
    let s = one(&got, &format!("gate:target:/repo#{SHA}"));
    assert_eq!(s.source, "gate");
    assert_eq!(s.blocks, 2, "queued and gating wait behind the fix");
    assert_eq!(s.age_ms, 3 * HOUR);
    assert!(
        s.title.contains("red"),
        "titled as the emergency: {}",
        s.title
    );
    assert!(
        s.brief.contains("cargo test -p letibot-tui"),
        "the failing step: {}",
        s.brief
    );
    assert!(
        s.brief.contains("the pane is 80 wide"),
        "the tail the queue stored: {}",
        s.brief
    );
    assert!(
        s.brief.contains("pk/one") && s.brief.contains("pk/two"),
        "what waits behind it: {}",
        s.brief
    );
}

/// Source 3, second half: a merge row that went red with nobody left to work it. Its author is
/// its review row's session; a live author is working it. `blocked` is the gate's own infra,
/// which is a re-run and not a session, so it is left out.
#[test]
fn a_failed_merge_row_is_offered_only_when_nobody_is_left_to_work_it() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-live", HOUR);
    merge_row(
        &store,
        "r-gone",
        "m-gone",
        "/repo",
        "pk/gone",
        "s-gone",
        MergeState::Failed,
        NOW - 5 * HOUR,
    );
    merge_row(
        &store,
        "r-live",
        "m-live",
        "/repo",
        "pk/live",
        "s-live",
        MergeState::Failed,
        NOW - HOUR,
    );
    merge_row(
        &store,
        "r-timeout",
        "m-timeout",
        "/repo",
        "pk/timeouts",
        "s-gone",
        MergeState::TimedOut,
        NOW - HOUR,
    );
    merge_row(
        &store,
        "r-conflict",
        "m-conflict",
        "/repo",
        "pk/conflicts",
        "",
        MergeState::Conflict,
        NOW - HOUR,
    );
    merge_row(
        &store,
        "r-blocked",
        "m-blocked",
        "/repo",
        "pk/blocked",
        "s-gone",
        MergeState::Blocked,
        NOW - HOUR,
    );

    let live = vec!["s-live".to_string()];
    let got = suggestions(&facts(&store, &live, &[]));
    assert_eq!(
        ids(&got),
        vec![
            "gate:merge:m-gone",
            "gate:merge:m-conflict",
            "gate:merge:m-timeout",
        ],
        "the red rows nobody is left to work, oldest first; a live author and a blocked row are out"
    );
    let s = &got[0];
    assert!(s.brief.contains("pk/gone"), "the branch: {}", s.brief);
    assert!(
        s.brief.contains("cargo test -p letibot-tui"),
        "the failing step and its tail: {}",
        s.brief
    );
    assert_eq!(s.blocks, 0, "a red row waits on nothing but its own fix");
    assert_eq!(s.age_ms, 5 * HOUR, "aged from the row's own clock");
}

/// Source 4: the follow-ups in a gap doc — a top-level `- ` bullet under a `## ` heading, with
/// the markup cut. A bullet before any heading, an indented one and a numbered item are not one.
#[test]
fn a_gap_bullet_is_offered_from_the_roots_and_from_the_gap_dirs() {
    let root = Root::new(
        "gap",
        &[(
            "docs/gap-flow.md",
            concat!(
                "# Gap\n\n",
                "- a bullet before any heading\n",
                "## Room\n\n",
                "- **WP1a, room.** Send the standing word in the header.\n",
                "  - a sub-bullet\n",
                "1. a numbered item\n",
                "## Gates\n\n",
                "- the queue needs a `why` on a stop.\n",
            ),
        )],
    );
    let gap_dir = Root::new(
        "gapdir",
        &[(
            "gap-followups.md",
            "## Left\n\n- the operator's own follow-up.\n",
        )],
    );

    let roots = vec![root.dir.clone()];
    let gaps = vec![gap_dir.dir.clone()];
    let store = Store::open_in_memory().expect("a store");
    let mut f = facts(&store, &[], &roots);
    f.gap_dirs = &gaps;
    let got = suggestions(&f);

    let titles: Vec<&str> = got.iter().map(|s| s.title.as_str()).collect();
    assert!(
        titles.contains(&"Send the standing word in the header."),
        "the bold lead-in is markup, not the row: {titles:?}"
    );
    assert!(
        titles.contains(&"the operator's own follow-up."),
        "`LETIBOT_GAP_DIRS` joins the read: {titles:?}"
    );
    assert!(
        titles.contains(&"the queue needs a `why` on a stop."),
        "a code span is left as written: {titles:?}"
    );
    assert!(
        !titles.iter().any(|t| t.contains("before any heading")),
        "a bullet with no heading over it is not a follow-up: {titles:?}"
    );
    assert!(
        !titles.iter().any(|t| t.contains("sub-bullet")),
        "only a top-level bullet is a follow-up: {titles:?}"
    );
    assert!(
        !titles.iter().any(|t| t.contains("numbered")),
        "a numbered list is not a follow-up: {titles:?}"
    );
    for s in &got {
        assert_eq!(s.source, "gap");
        assert_eq!(s.blocks, 0);
        assert!(
            s.brief.contains("Room") || s.brief.contains("Gates") || s.brief.contains("Left"),
            "the heading the bullet sits under: {}",
            s.brief
        );
    }
}

/// The rank end to end: blocks first, then the oldest fact, then the id; `n` is the cap.
#[test]
fn the_rank_is_blocks_then_age_then_id_and_n_caps_the_list() {
    let store = Store::open_in_memory().expect("a store");
    red_target(&store, "/repo", HOUR);
    merge_row(
        &store,
        "r-1",
        "m-1",
        "/repo",
        "pk/one",
        "s-gone",
        MergeState::Queued,
        NOW,
    );
    merge_row(
        &store,
        "r-2",
        "m-2",
        "/repo",
        "pk/two",
        "s-gone",
        MergeState::Queued,
        NOW,
    );
    session(&store, "s-old", 20 * HOUR);
    session(&store, "s-mid", 5 * HOUR);
    board(
        &store,
        "s-old",
        &[row("the oldest unclaimed row", TodoStatus::Pending)],
    );
    board(
        &store,
        "s-mid",
        &[
            row("a row two wait on", TodoStatus::Pending),
            waits_on(row("x", TodoStatus::Pending), "a row two wait on"),
            waits_on(row("y", TodoStatus::Pending), "a row two wait on"),
        ],
    );
    // Two facts with the same blocks and the same age: the id breaks the tie, so the order of a
    // read never depends on the store's row order.
    session(&store, "s-tie", 10 * HOUR);
    board(
        &store,
        "s-tie",
        &[
            row("aaa", TodoStatus::Pending),
            row("bbb", TodoStatus::Pending),
        ],
    );

    let got = suggestions(&facts(&store, &[], &[]));
    assert_eq!(
        ids(&got),
        vec![
            // The red tip: two open rows land behind its fix.
            format!("gate:target:/repo#{SHA}"),
            // Then the board row two open rows wait on.
            "board:s-mid#a-row-two-wait-on".to_string(),
            // Then the zero-block facts, oldest first.
            "board:s-old#the-oldest-unclaimed-row".to_string(),
            "board:s-tie#aaa".to_string(),
            "board:s-tie#bbb".to_string(),
        ],
        "blocks, then age, then id: {:?}",
        ids(&got)
    );

    let two = suggestions(&SuggestFacts {
        n: 2,
        ..facts(&store, &[], &[])
    });
    assert_eq!(two.len(), 2, "`n` is the cap: {:?}", ids(&two));
}

/// The model rule: the box's default, and the strong model for a row whose own words name the
/// heavy ground. No strong model named is no strong model offered.
#[test]
fn a_row_that_names_heavy_ground_gets_the_strong_model() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", HOUR);
    board(
        &store,
        "s-gone",
        &[
            row("the TUI pane clips at 80", TodoStatus::Pending),
            row("the wire frame for the queue", TodoStatus::Pending),
            row("a plain docs fix", TodoStatus::Pending),
        ],
    );

    let mut f = facts(&store, &[], &[]);
    f.model_heavy = Some("kimi-coding/k3.1-pro");
    let got = suggestions(&f);
    let model = |t: &str| {
        got.iter()
            .find(|s| s.title == t)
            .unwrap_or_else(|| panic!("the row {t}: {:?}", ids(&got)))
            .model
            .clone()
    };
    assert_eq!(model("the TUI pane clips at 80"), "kimi-coding/k3.1-pro");
    assert_eq!(
        model("the wire frame for the queue"),
        "kimi-coding/k3.1-pro"
    );
    assert_eq!(model("a plain docs fix"), "glm/glm-5.4");

    let plain = suggestions(&facts(&store, &[], &[]));
    assert!(
        plain.iter().all(|s| s.model == "glm/glm-5.4"),
        "no strong model named, none offered: {plain:?}"
    );
}

/// Every offer says where it would run, in the words packages already use, and it says the same
/// thing for all four sources: v1 picks no placement.
#[test]
fn every_offer_names_the_package_placement() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", HOUR);
    board(&store, "s-gone", &[row("a row", TodoStatus::Pending)]);
    red_target(&store, "/repo", HOUR);
    let root = Root::new("place", &[("TODO.md", "- [ ] R30 a row\n")]);
    let gap = Root::new("placegap", &[("gap-x.md", "## H\n\n- a follow-up.\n")]);
    let roots = vec![root.dir.clone()];
    let gaps = vec![gap.dir.clone()];
    let mut f = facts(&store, &[], &roots);
    f.gap_dirs = &gaps;

    let got = suggestions(&f);
    assert!(got.len() >= 4, "one offer per source: {:?}", ids(&got));
    assert!(
        got.iter()
            .all(|s| s.placement == "host worktree off origin/main"),
        "the placement is the convention, not a choice: {got:?}"
    );
}

/// The ids are stable across reads: the same facts read twice are the same ids, so a head can
/// tell a new offer from one it has already drawn.
#[test]
fn the_ids_are_stable_across_reads() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", HOUR);
    board(
        &store,
        "s-gone",
        &[row("the same row, read twice", TodoStatus::Pending)],
    );
    let first = suggestions(&facts(&store, &[], &[]));
    let second = suggestions(&facts(&store, &[], &[]));
    assert_eq!(ids(&first), ids(&second), "a head tells new from seen");
    assert_eq!(
        first[0].id, "board:s-gone#the-same-row-read-twice",
        "the id names the source and the fact"
    );
}

/// `LETIBOT_GAP_DIRS` is the door the operator's design dir walks through: colon-separated, `~`
/// expanded, empty entries dropped.
#[test]
fn gap_dirs_splits_the_door_and_expands_the_home() {
    let dirs = gap_dirs_from("/a::~/design::~/other");
    assert_eq!(dirs.len(), 2, "empty entries are not directories: {dirs:?}");
    assert_eq!(dirs[0], Path::new("/a"));
    let home = std::env::var("HOME").expect("HOME in the test environment");
    assert_eq!(dirs[1], PathBuf::from(home).join("design"));
    assert!(gap_dirs_from("").is_empty());
    assert!(
        gap_dirs_from("~").is_empty(),
        "the home itself is not a gap dir"
    );
    assert!(gap_dirs_from("  ").is_empty());
}

/// A path that is not there is not a fact: the walk skips what it cannot read and still answers
/// with the rest.
#[test]
fn a_path_that_is_not_there_offers_nothing_rather_than_failing() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", HOUR);
    board(
        &store,
        "s-gone",
        &[row("still offered", TodoStatus::Pending)],
    );
    let roots = vec![PathBuf::from("/nonexistent-suggest-root")];
    let gaps = vec![PathBuf::from("/nonexistent-suggest-gaps")];
    let mut f = facts(&store, &[], &roots);
    f.gap_dirs = &gaps;
    let got = suggestions(&f);
    assert_eq!(
        got.len(),
        1,
        "the file sources read nothing: {:?}",
        ids(&got)
    );
    assert_eq!(got[0].id, "board:s-gone#still-offered");
}

/// A row waiting on a job or a child is not work: only an edge-free, when-free open row is.
#[test]
fn a_row_waiting_on_a_job_or_a_child_is_not_offered() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", HOUR);
    board(
        &store,
        "s-gone",
        &[
            waits_until_job(row("wait on the job", TodoStatus::Pending), "j1"),
            waits_for_child(row("wait on the child", TodoStatus::Pending), "s-child"),
            row("free to take", TodoStatus::Pending),
        ],
    );
    let got = suggestions(&facts(&store, &[], &[]));
    assert_eq!(got.len(), 1, "{:?}", ids(&got));
    assert_eq!(got[0].title, "free to take");
}

/// A put-away session's board is history, not unclaimed work.
#[test]
fn an_archived_sessions_board_is_not_offered() {
    let store = Store::open_in_memory().expect("a store");
    session(&store, "s-gone", HOUR);
    session(&store, "s-archived", HOUR);
    board(
        &store,
        "s-gone",
        &[row("the live list's row", TodoStatus::Pending)],
    );
    board(
        &store,
        "s-archived",
        &[row("the archived row", TodoStatus::Pending)],
    );
    store
        .set_archived("s-archived", true, Some("done"))
        .expect("archived");

    let got = suggestions(&facts(&store, &[], &[]));
    assert_eq!(got.len(), 1, "the archive is history: {:?}", ids(&got));
    assert_eq!(got[0].id, "board:s-gone#the-live-lists-row");
    assert_eq!(
        store
            .list_sessions_archived(Archived::Yes)
            .expect("the archive")
            .len(),
        1,
        "the row really is archived"
    );
}
