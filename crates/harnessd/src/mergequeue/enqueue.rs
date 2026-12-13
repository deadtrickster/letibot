//! A session puts a branch it holds up for review. The row is the one a finished child gets
//! (`review::enqueue_finished`), and the checks are the ones the queue would apply to it later,
//! said at the door.

use std::path::Path;

use letibot_tokencore::store::{
    MergePriority, MergeState, NewReview, ReviewKind, ReviewRow, ReviewState, Store,
};

use super::{gate, git, settings};

fn slug(branch: &str) -> String {
    let s: String = branch
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    s.trim_matches('-').chars().take(40).collect()
}

/// The `approved` row holding `branch`, if one does - the newest, because a branch that was put up
/// again after an older approval may carry both on the books.
fn approved_for<'a>(rows: &'a [ReviewRow], branch: &str) -> Option<&'a ReviewRow> {
    rows.iter()
        .filter(|r| r.branch == branch && r.state == ReviewState::Approved)
        .max_by_key(|r| r.state_ms)
}

/// The head an approval judged: `reviewed_sha`, or the head the row was queued at for a row approved
/// by a build that did not record it.
fn judged_head(r: &ReviewRow) -> String {
    r.reviewed_sha
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| r.head_sha.clone())
}

/// Put `branch` of `repo` up for review onto `target` (the project's when `None`), for `brief`.
/// Every refusal names what is missing and changes nothing.
#[allow(clippy::too_many_arguments)] // each is a separate fact about the one row
pub fn enqueue_branch(
    store: &Store,
    repo: &Path,
    branch: &str,
    target: Option<&str>,
    brief: &str,
    session: &str,
    fixes_red: bool,
    now: u64,
) -> Result<ReviewRow, String> {
    let key = repo.display().to_string();
    let branch = branch.trim();
    if brief.trim().is_empty() {
        return Err(
            "say what the work is for (`for`): the reviewer judges the branch against it".into(),
        );
    }
    let configured = settings::for_repository(repo)
        .ok()
        .and_then(|s| settings::target_for(repo, &s));
    let Some(target) = target.map(str::to_string).or(configured.clone()) else {
        return Err(format!(
            "{key} has no target branch: name one with `target`"
        ));
    };
    let Some(tip) = git::branch_head(repo, &target) else {
        return Err(format!(
            "target `{target}` is not a branch of {key}{}",
            configured
                .map(|c| format!(" (the project lands on `{c}`)"))
                .unwrap_or_default()
        ));
    };
    // A branch that fixes a red target is the one row a red target lets through, so it is
    // marked only while the target IS red, and with the red tip it answers.
    let fixes = if fixes_red {
        match store
            .target_health(&key, &target)
            .map_err(|e| e.to_string())?
        {
            Some(h) if h.state == letibot_tokencore::store::HealthState::Red => Some(h.sha),
            _ => {
                return Err(format!(
                    "`{target}` is not red, so there is no red tip for `{branch}` to fix: enqueue it \
                     without `fixes_red`"
                ));
            }
        }
    } else {
        None
    };
    if branch == target {
        return Err(format!(
            "`{branch}` is the target itself; name the branch that is to land on it"
        ));
    }
    match gate::declared_gate(repo, &tip) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Err(format!(
                "`{target}` declares no gate in AGENTS.md at {tip} - no `## Merge gate`, \
                 `## Quick gate` or `## Full gate` section - so nothing could judge or land the \
                 branch. Propose one to the operator first (`merge_gate`)"
            ));
        }
        Err(e) => return Err(format!("the gate could not be read from `{target}`: {e}")),
    }
    let Some(head) = git::branch_head(repo, branch) else {
        return Err(format!(
            "branch `{branch}` is not in {key}: the queue reads local branches, so fetch or \
             create it there first"
        ));
    };
    let remotes = git::git(repo, &["remote"]).unwrap_or_default();
    if !remotes.trim().is_empty() {
        let held = git::git(repo, &["branch", "-r", "--contains", &head]).unwrap_or_default();
        if held.trim().is_empty() {
            return Err(format!(
                "branch `{branch}` at {head} is not pushed: no remote branch contains it. Push \
                 it, then enqueue"
            ));
        }
    }
    if git::is_ancestor(repo, &head, &tip).unwrap_or(false) {
        return Err(format!(
            "`{branch}` is already on `{target}` (its head {head} is in the target's history), \
             so there is nothing to review"
        ));
    }
    let id = format!(
        "{}-{}",
        slug(branch),
        head.chars().take(8).collect::<String>()
    );
    let existing = store.review_rows(Some(&key)).map_err(|e| e.to_string())?;
    if let Some(r) = existing.iter().find(|r| {
        // An `approved` row is not *held* here - the next arm is the one that says whether its
        // approval still holds the branch, which is a fact about its landings.
        r.state != ReviewState::Approved
            && (r.id == id || (r.branch == branch && r.state.is_open()))
    }) {
        // A branch already waiting that is now said to fix the red is marked, not refused: the
        // red hold is the only thing between it and its review.
        if let Some(red) = fixes.as_deref()
            && r.fixes.is_none()
            && r.state == ReviewState::Waiting
        {
            let why = format!("{session} says `{branch}` fixes the red tip {red}");
            let moved = store
                .move_review(
                    &r.id,
                    ReviewState::Waiting,
                    ReviewState::Waiting,
                    &letibot_tokencore::store::Move::new(session, why)
                        .set("fixes", red.to_string()),
                    now,
                )
                .map_err(|e| format!("`{}` could not be marked as the fix: {e}", r.id))?;
            if !moved {
                return Err(format!("`{}` moved while you asked; look again", r.id));
            }
            return store
                .review_row(&r.id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("`{}` was marked and read back as nothing", r.id));
        }
        return Err(format!(
            "`{branch}` is already held as `{}` ({}): {}. `queue` with `action: \"status\"` shows \
             why it is where it is",
            r.id,
            r.state.as_str(),
            r.evidence.lines().next().unwrap_or_default()
        ));
    }
    if let Some(r) = approved_for(&existing, branch) {
        let merges = store.merge_rows(Some(&key)).map_err(|e| e.to_string())?;
        let landing = super::landing_in_line(&merges, &r.id);
        let judged = judged_head(r);
        // The verdict is a judgement of a CHANGE, not of a sha (decision 6, and the same
        // `change_id` the landing's own check uses), so a rebase of the branch still carries it.
        let same = judged == head
            || matches!(
                (
                    git::change_id(repo, &tip, &head),
                    git::change_id(repo, &tip, &judged)
                ),
                (Some(a), Some(b)) if !a.is_empty() && a == b
            );
        if let Some(m) = landing.filter(|_| same) {
            return Err(format!(
                "`{branch}` is approved as `{}` and `{}` is landing it{}",
                r.id,
                m.id,
                match m.state {
                    MergeState::Blocked => format!(
                        ": its landing is `blocked`, so `restart {}` puts it back in line or \
                         `rm {}` takes it out",
                        m.id, m.id
                    ),
                    other => format!(" (`{}`)", other.as_str()),
                }
            ));
        }
        // A gate running the head it approved is the one that decides what happens to a branch
        // that moved: its `land` sends the row back to review, or carries it. A door that moved
        // both rows underneath it would have two writers on one branch.
        if let Some(m) = landing.filter(|m| m.state == MergeState::Gating) {
            return Err(format!(
                "`{branch}` moved after its approval (approved {}, now {head}) and `{}` is gating \
                 the head it approved: that gate's `land` is what sends the branch back to review",
                r.head_sha, m.id
            ));
        }
        if same {
            let why = format!(
                "the approval of `{branch}` carried to {head}: it is a rebase of the change judged \
                 at {judged}, so the verdict stands and this head goes straight to landing"
            );
            let carried = store
                .carry_approval(&r.id, &judged, &head, session, &why, now)
                .map_err(|e| format!("the approval could not be carried: {e}"))?;
            if !carried {
                return Err(format!("`{}` moved while you asked; look again", r.id));
            }
        } else {
            let why = format!(
                "`{branch}` moved after its approval (approved {judged}, now {head}): the change \
                 is not the one that was judged, so it goes back to review"
            );
            let again = store
                .review_again(&r.id, &head, session, &why, now)
                .map_err(|e| format!("the row could not go back to review: {e}"))?;
            if !again {
                return Err(format!("`{}` moved while you asked; look again", r.id));
            }
        }
        let row = store
            .review_row(&r.id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("`{}` was moved and read back as nothing", r.id))?;
        if let Err(e) = super::waits::watch(
            store,
            &row.repository,
            &super::waits::Waiting::Row(row.id.clone()),
            session,
        ) {
            eprintln!(
                "  merge queue: `{}` is queued and the wait for its gate could not be written: \
                 {e}",
                row.id
            );
        }
        return Ok(row);
    }
    let base = git::git(repo, &["merge-base", &tip, &head])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let new = NewReview {
        id: id.clone(),
        repository: key,
        target: target.clone(),
        kind: ReviewKind::Branch,
        session_id: session.to_string(),
        branch: branch.to_string(),
        worktree: None,
        base_sha: base,
        head_sha: head,
        brief: brief.trim().to_string(),
        priority: if fixes.is_some() {
            MergePriority::Urgent
        } else {
            MergePriority::Subagent
        },
        evidence: match &fixes {
            Some(red) => format!(
                "put up for review onto `{target}` by {session} - it fixes the red tip {red}"
            ),
            None => format!("put up for review onto `{target}` by {session}"),
        },
        fixes,
    };
    let born = store
        .enqueue_review(&new, session, now)
        .map_err(|e| format!("the review row could not be written: {e}"))?;
    if !born {
        return Err(format!("`{id}` is already in the queue"));
    }
    let row = store
        .review_row(&id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("the review row `{id}` was written and read back as nothing"))?;
    // The session that put the branch up is woken with the verdict: the row exists now, so a wait
    // that could not be written is said and does not take the enqueue down with it.
    if let Err(e) = super::waits::watch(
        store,
        &row.repository,
        &super::waits::Waiting::Row(row.id.clone()),
        session,
    ) {
        eprintln!(
            "  merge queue: `{}` is queued and the wait for its gate could not be written: {e}",
            row.id
        );
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mergequeue::serve::tests::{TempDir, commit, repo, sh};
    use letibot_tokencore::store::{Approval, Move};

    fn go(
        store: &Store,
        repo: &Path,
        branch: &str,
        target: Option<&str>,
    ) -> Result<ReviewRow, String> {
        enqueue_branch(
            store,
            repo,
            branch,
            target,
            "wire the thing",
            "s-me",
            false,
            5,
        )
    }

    /// An approved row and its landing, the pair `approve_review` writes in one transaction.
    fn approve(store: &Store, id: &str, head: &str, merge_id: &str) {
        assert!(
            store
                .approve_review(
                    id,
                    &Approval {
                        expect: ReviewState::Waiting,
                        expect_owner: None,
                        reviewed_sha: head.into(),
                        reviewed_base: String::new(),
                        by: "reviewer:sub-1".into(),
                        reasons: vec!["fine".into()],
                        files: vec![],
                        commands: vec![],
                        why: "accepted by a reviewer".into(),
                        merge_id: merge_id.into(),
                    },
                    6,
                )
                .unwrap()
        );
    }

    /// The door that started this: a branch approved, its landing withdrawn, the branch then force-pushed
    /// to a rebase. The verdict judges a CHANGE (decision 6), so the rebase carries it and the new head
    /// goes straight to landing - where every door used to refuse the row for ever.
    #[test]
    fn a_rebase_after_approval_carries_the_approval_to_the_new_head() {
        let (_dir, repo, store) = fixture("enqueue-carry");
        let key = repo.display().to_string();
        sh(&repo, &["checkout", "-q", "-b", "feat/r"]);
        let judged = commit(&repo, "r.txt", "r\n", "work");
        sh(&repo, &["checkout", "-q", "main"]);

        let q = go(&store, &repo, "feat/r", None).expect("queued");
        approve(&store, &q.id, &judged, "m-r-first");
        assert!(
            store
                .move_merge(
                    "m-r-first",
                    MergeState::Queued,
                    MergeState::Withdrawn,
                    &Move::new("operator:s-op", "the author withdrew the landing"),
                    7,
                )
                .unwrap()
        );

        // `main` moves and the branch is rebased onto it: the same patch under a new sha.
        commit(&repo, "other.txt", "other\n", "somebody else's work");
        sh(&repo, &["checkout", "-q", "feat/r"]);
        sh(&repo, &["rebase", "-q", "main"]);
        let moved = sh(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(moved, judged);

        let row = go(&store, &repo, "feat/r", None).expect("the new head is taken");
        assert_eq!(row.state, ReviewState::Approved, "carried: {row:?}");
        assert_eq!(row.id, q.id, "one branch is one row");
        assert_eq!(row.head_sha, moved);
        assert_eq!(row.reviewed_sha.as_deref(), Some(moved.as_str()));
        assert!(row.evidence.contains("carried"), "{}", row.evidence);
        let landings = store.merge_rows(Some(&key)).unwrap();
        let fresh = landings
            .iter()
            .find(|m| m.approved_sha == moved)
            .unwrap_or_else(|| panic!("a landing at the new head: {landings:?}"));
        assert_eq!(fresh.state, MergeState::Queued, "{fresh:?}");
        assert_eq!(fresh.review_id, q.id);
        assert_eq!(
            landings.len(),
            2,
            "the withdrawn landing is history, not a second one: {landings:?}"
        );
    }

    /// A commit nobody judged is not the change that was approved: the row goes back to review at the
    /// new head, and the landing it still had in line ends `moved` - `send_back_to_review`'s rule, said
    /// by the door that noticed instead of by the next pass of a gate nobody is running.
    #[test]
    fn a_branch_that_moves_with_a_new_change_goes_back_to_review() {
        let (_dir, repo, store) = fixture("enqueue-moved");
        let key = repo.display().to_string();
        sh(&repo, &["checkout", "-q", "-b", "feat/m"]);
        let judged = commit(&repo, "m.txt", "m\n", "work");
        sh(&repo, &["checkout", "-q", "main"]);

        let q = go(&store, &repo, "feat/m", None).expect("queued");
        approve(&store, &q.id, &judged, "m-m-first");
        sh(&repo, &["checkout", "-q", "feat/m"]);
        let moved = commit(&repo, "m2.txt", "more\n", "unreviewed");

        let row = go(&store, &repo, "feat/m", None).expect("the new head is taken");
        assert_eq!(row.state, ReviewState::Waiting, "{row:?}");
        assert_eq!(row.id, q.id);
        assert_eq!(row.head_sha, moved);
        assert!(row.reviewed_sha.is_none(), "no verdict to inherit: {row:?}");
        assert!(row.verdict.is_none(), "{row:?}");
        assert!(
            row.evidence.contains("goes back to review"),
            "{}",
            row.evidence
        );
        assert_eq!(
            store.review_rows(Some(&key)).unwrap().len(),
            1,
            "one branch is one row"
        );
        let landing = store.merge_row("m-m-first").unwrap().unwrap();
        assert_eq!(landing.state, MergeState::Moved, "{landing:?}");
    }

    /// A landing still in line is already doing it, so the branch is not put up a second time - and a
    /// rebase of the judged change is `land`'s own decision (decision 6) to make, not this door's.
    #[test]
    fn a_landing_still_in_line_is_not_put_up_twice() {
        let (_dir, repo, store) = fixture("enqueue-inline");
        let key = repo.display().to_string();
        sh(&repo, &["checkout", "-q", "-b", "feat/l"]);
        let judged = commit(&repo, "l.txt", "l\n", "work");
        sh(&repo, &["checkout", "-q", "main"]);

        let q = go(&store, &repo, "feat/l", None).expect("queued");
        approve(&store, &q.id, &judged, "m-l-first");
        assert_eq!(
            go(&store, &repo, "feat/l", None).unwrap_err(),
            format!(
                "`feat/l` is approved as `{}` and `m-l-first` is landing it (`queued`)",
                q.id
            )
        );

        commit(&repo, "other.txt", "other\n", "a hand commit");
        sh(&repo, &["checkout", "-q", "feat/l"]);
        sh(&repo, &["rebase", "-q", "main"]);
        let why = go(&store, &repo, "feat/l", None).unwrap_err();
        assert!(
            why.contains("is approved as") && why.contains("is landing it"),
            "{why}"
        );
        assert_eq!(
            store.merge_rows(Some(&key)).unwrap().len(),
            1,
            "no second landing was born"
        );
    }

    /// A branch that says it fixes the red target carries the red tip, so the red hold lets it
    /// through; on a target that is not red the claim is refused.
    #[test]
    fn a_branch_that_fixes_the_red_target_carries_its_tip() {
        let (_dir, repo, store) = fixture("enqueue-fixes-red");
        let key = repo.display().to_string();
        sh(&repo, &["checkout", "-q", "-b", "fix/red"]);
        commit(&repo, "f.txt", "f\n", "the fix");
        sh(&repo, &["checkout", "-q", "main"]);
        let fix = |store: &Store| {
            enqueue_branch(
                store,
                &repo,
                "fix/red",
                None,
                "fix the red",
                "s-me",
                true,
                5,
            )
        };
        let why = fix(&store).unwrap_err();
        assert!(why.contains("is not red"), "{why}");

        let red = git::branch_head(&repo, "main").unwrap();
        store
            .set_target_health(
                &letibot_tokencore::store::TargetHealth {
                    repository: key,
                    target: "main".into(),
                    sha: red.clone(),
                    state: letibot_tokencore::store::HealthState::Red,
                    checked_ms: 1,
                    evidence: "cargo test failed".into(),
                    gate_steps: Vec::new(),
                },
                "test",
            )
            .unwrap();
        let row = fix(&store).expect("queued as the fix");
        assert_eq!(row.fixes.as_deref(), Some(red.as_str()));
        assert!(
            row.evidence.contains("fixes the red tip"),
            "{}",
            row.evidence
        );

        // One already waiting without the claim is marked rather than refused.
        sh(&repo, &["checkout", "-q", "-b", "fix/later"]);
        commit(&repo, "g.txt", "g\n", "another fix");
        sh(&repo, &["checkout", "-q", "main"]);
        let plain = go(&store, &repo, "fix/later", None).expect("queued");
        assert_eq!(plain.fixes, None);
        let marked = enqueue_branch(&store, &repo, "fix/later", None, "fix", "s-me", true, 6)
            .expect("marked");
        assert_eq!(marked.id, plain.id);
        assert_eq!(marked.fixes.as_deref(), Some(red.as_str()));
    }

    fn fixture(name: &str) -> (TempDir, std::path::PathBuf, Store) {
        let dir = TempDir::new(name);
        let repo = repo(&dir.0);
        let store = Store::open(&dir.0.join("sessions.db")).unwrap();
        (dir, repo, store)
    }

    #[test]
    fn a_branch_with_commits_is_put_up_and_each_missing_thing_is_named() {
        let (_dir, repo, store) = fixture("enqueue");
        sh(&repo, &["checkout", "-q", "-b", "feat/x"]);
        let head = commit(&repo, "x.txt", "x\n", "work");
        sh(&repo, &["checkout", "-q", "main"]);

        let q = go(&store, &repo, "feat/x", None).expect("queued");
        assert_eq!(q.state, ReviewState::Waiting);
        assert_eq!(q.target, "main");
        assert_eq!(q.head_sha, head);
        assert_eq!(q.session_id, "s-me");
        assert_eq!(q.brief, "wire the thing");

        let held = go(&store, &repo, "feat/x", None).unwrap_err();
        assert!(
            held.contains("already held") && held.contains(&q.id),
            "{held}"
        );

        let none =
            enqueue_branch(&store, &repo, "feat/x", None, " ", "s-me", false, 5).unwrap_err();
        assert!(none.contains("what the work is for"), "{none}");

        let target = go(&store, &repo, "feat/x", Some("nope")).unwrap_err();
        assert!(target.contains("`nope` is not a branch"), "{target}");

        let missing = go(&store, &repo, "feat/none", None).unwrap_err();
        assert!(missing.contains("`feat/none` is not in"), "{missing}");

        let landed = go(&store, &repo, "main", Some("feat/x")).unwrap_err();
        assert!(landed.contains("already on"), "{landed}");
    }

    #[test]
    fn a_target_without_a_merge_gate_is_refused_by_name() {
        let (_dir, repo, store) = fixture("enqueue-nogate");
        sh(&repo, &["checkout", "-q", "-b", "ungated"]);
        commit(&repo, "AGENTS.md", "# agents\n", "drop the gate");
        sh(&repo, &["checkout", "-q", "-b", "feat/y", "main"]);
        commit(&repo, "y.txt", "y\n", "work");
        let why = go(&store, &repo, "feat/y", Some("ungated")).unwrap_err();
        assert!(why.contains("declares no gate"), "{why}");
        assert!(why.contains("`## Merge gate`"), "{why}");
    }

    #[test]
    fn an_unpushed_branch_is_refused_until_a_remote_holds_it() {
        let (dir, repo, store) = fixture("enqueue-push");
        let remote = dir.0.join("remote.git");
        sh(&dir.0, &["init", "-q", "--bare", &remote.to_string_lossy()]);
        sh(
            &repo,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        sh(&repo, &["push", "-q", "origin", "main"]);
        sh(&repo, &["checkout", "-q", "-b", "feat/z"]);
        commit(&repo, "z.txt", "z\n", "work");
        sh(&repo, &["checkout", "-q", "main"]);
        let why = go(&store, &repo, "feat/z", None).unwrap_err();
        assert!(why.contains("not pushed"), "{why}");
        sh(&repo, &["push", "-q", "origin", "feat/z"]);
        go(&store, &repo, "feat/z", None).expect("pushed, so queued");
    }
}
