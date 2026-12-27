//! The landing worktree's place, on temporary repositories.

use super::*;
use crate::mergequeue::serve::tests::{TempDir, branch, commit, repo, sh};
use crate::mergequeue::settings::{QueueSettings, target_for};

/// The landing tree is made outside `.git` and reused: made under the landing root, keyed by the
/// repository; the second call reuses it - its ignored build cache kept - and resets it clean.
#[test]
fn the_landing_worktree_is_made_outside_git_and_reused() {
    let dir = TempDir::new("landing-place");
    let repo = repo(&dir.0);
    let root = dir.0.join("landing");
    let tip = sh(&repo, &["rev-parse", "main"]);
    let wt = landing_worktree_in(&root, &repo, &tip).unwrap();
    assert!(wt.starts_with(&root), "{}", wt.display());
    assert!(!wt.starts_with(repo.join(".git")), "{}", wt.display());
    assert!(!repo.join(".git").join(OLD_LANDING_NAME).exists());
    let name = wt.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("repo-") && name.len() == "repo-".len() + 12,
        "{name}"
    );
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), tip);
    // A worktree of the repository: the target's ref is the repository's own.
    assert!(sh(&repo, &["worktree", "list", "--porcelain"]).contains(&wt.display().to_string()));

    std::fs::create_dir_all(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/cache"), "minutes\n").unwrap();
    std::fs::write(repo.join(".git/info/exclude"), "target/\n").unwrap();
    std::fs::write(wt.join("a.txt"), "dirtied by a gate\n").unwrap();
    std::fs::write(wt.join("stray"), "left by a gate\n").unwrap();
    let again = landing_worktree_in(&root, &repo, &tip).unwrap();
    assert_eq!(again, wt, "the same tree");
    assert_eq!(
        std::fs::read_to_string(wt.join("target/cache")).unwrap(),
        "minutes\n",
        "the build cache is kept"
    );
    assert_eq!(std::fs::read_to_string(wt.join("a.txt")).unwrap(), "one\n");
    assert!(!wt.join("stray").exists(), "reset clean");

    // Any path of the repository names the same landing tree; another repository of the same
    // name does not.
    let (linked, _, _) = branch(&repo, "x", "x.txt");
    assert_eq!(landing_dir_in(&root, &linked), wt);
    let other = TempDir::new("landing-place");
    let other_repo = crate::mergequeue::serve::tests::repo(&other.0);
    assert_ne!(landing_dir_in(&root, &other_repo), wt);
}

/// The migration: an old `.git/letibot-landing` is removed the git way (and pruned) the first time
/// the new tree is made, and nothing else in `.git` is touched.
#[test]
fn an_old_landing_worktree_in_git_is_migrated_away() {
    let dir = TempDir::new("landing-migrate");
    let repo = repo(&dir.0);
    let old = repo.join(".git").join(OLD_LANDING_NAME);
    sh(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            &old.to_string_lossy(),
            "main",
        ],
    );
    std::fs::create_dir_all(old.join("target")).unwrap();
    std::fs::write(old.join("target/big"), "x").unwrap();
    std::fs::write(repo.join(".git/keep-me"), "the repository's own\n").unwrap();
    let tip = sh(&repo, &["rev-parse", "main"]);
    let root = dir.0.join("landing");
    let wt = landing_worktree_in(&root, &repo, &tip).unwrap();
    assert!(!old.exists(), "the old tree is gone");
    let list = sh(&repo, &["worktree", "list", "--porcelain"]);
    assert!(!list.contains(OLD_LANDING_NAME), "and pruned: {list}");
    assert!(list.contains(&wt.display().to_string()), "{list}");
    assert_eq!(
        std::fs::read_to_string(repo.join(".git/keep-me")).unwrap(),
        "the repository's own\n"
    );
    assert_eq!(migrate_old_landing(&repo), None, "once");
}

/// No test makes anything in the box's real `~/.local/share/letibot`: a fixture's config has no
/// landing root, a unit test cannot resolve the real one, and landing or granting under it fails the
/// test.
#[test]
fn a_test_never_reaches_the_real_landing_root() {
    assert_eq!(
        crate::config::Config::for_this_box("/tmp").landing_root,
        None,
        "a fixture lands nowhere real"
    );
    if std::env::var_os(LANDING_ROOT_ENV).is_none() {
        assert!(
            landing_root().is_err(),
            "a unit test has no real landing root"
        );
    }
    let Some(real) = letibot_data_dir() else {
        letibot_tokencore::apparatus::absent(
            "a data directory, whose landing root this test guards",
        );
        return;
    };
    let caught = std::panic::catch_unwind(|| guard_not_real(&real.join("landing")));
    assert!(caught.is_err(), "the guard fails a test that reaches it");
    guard_not_real(std::path::Path::new("/tmp/elsewhere"));
}

/// The main checkout is never a worktree of itself, and never removed - a row's `worktree` column is
/// text somebody wrote, and this is the only thing between a sweep and `rm -rf` of a checkout.
/// Another repository's tree is not this one's either.
#[test]
fn the_main_checkout_is_not_a_worktree_anybody_may_remove() {
    let dir = TempDir::new("rail");
    let repo = repo(&dir.0);
    assert!(
        !is_worktree_of(&repo, &repo),
        "the repository's own `.git` is a directory, not a link into `worktrees`"
    );
    let kept = remove_worktree(&repo, &repo, "agent/none").unwrap_err();
    assert!(kept.contains("is not a worktree of"), "{kept}");
    assert!(repo.join("a.txt").exists(), "nothing was removed");

    let other = TempDir::new("rail-other");
    let other_repo = crate::mergequeue::serve::tests::repo(&other.0);
    let (theirs, _, _) = branch(&other_repo, "theirs", "t.txt");
    assert!(
        !is_worktree_of(&theirs, &repo),
        "a tree of another repository is not this one's to remove"
    );

    let (mine, _, _) = branch(&repo, "mine", "m.txt");
    assert!(is_worktree_of(&mine, &repo));
    remove_worktree(&repo, &mine, "agent/mine").unwrap();
    assert!(!mine.exists(), "its own worktree goes");
}

/// A tree git can no longer read is kept, not removed: a `worktree add` whose bookkeeping was
/// pruned behind it leaves a directory git answers `fatal: not a git repository` for, and whether it
/// holds work cannot be told. The sentence says which tree, so a person can look.
#[test]
fn a_worktree_git_no_longer_reads_is_kept_and_said() {
    let dir = TempDir::new("forgotten");
    let repo = repo(&dir.0);
    let (wt, _, _) = branch(&repo, "forgot", "f.txt");
    std::fs::create_dir_all(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/cache"), "32 GB, in the story\n").unwrap();
    std::fs::remove_dir_all(repo.join(".git").join("worktrees")).unwrap();
    assert!(wt.exists(), "the directory is still there");
    let kept = remove_worktree(&repo, &wt, "agent/forgot").unwrap_err();
    assert!(kept.contains("not a git repository"), "{kept}");
    assert!(wt.exists(), "and nothing was removed from it");
    assert!(wt.join("target/cache").exists(), "the cache is still there");
}

/// A tree with work in it is not removed, and the sentence names the file - the branch may not carry
/// what was never committed.
#[test]
fn a_dirty_worktree_is_refused_by_name() {
    let dir = TempDir::new("refuse-dirty");
    let repo = repo(&dir.0);
    let (wt, _, _) = branch(&repo, "dirt", "d.txt");
    std::fs::write(wt.join("draft.md"), "not committed\n").unwrap();
    let kept = remove_worktree(&repo, &wt, "agent/dirt").unwrap_err();
    assert!(kept.contains("draft.md"), "{kept}");
    assert!(wt.exists());
}

/// The daemon's own leftover logs do not keep a landed branch's tree: `.letibot/*.jsonl` that older
/// builds wrote into the workspace are not the child's work; a note it wrote is.
#[test]
fn a_tree_holding_only_the_daemons_logs_is_retired_and_one_with_work_is_kept() {
    let dir = TempDir::new("retire-leftovers");
    let repo = repo(&dir.0);
    let (wt, _, _) = branch(&repo, "logs", "l.txt");
    std::fs::create_dir_all(wt.join(".letibot")).unwrap();
    for f in [
        "delivery-log.jsonl",
        "context-claims.jsonl",
        "notes-offers.jsonl",
    ] {
        std::fs::write(wt.join(".letibot").join(f), "{}\n").unwrap();
    }
    assert!(uncommitted_work(&wt).unwrap().is_empty());
    retire_branch(&repo, "agent/logs", Some(&wt.to_string_lossy())).unwrap();
    assert!(!wt.exists());
    // The second call is a no-op, not a failure: a sweep runs on every pass, and the pass after a
    // release must not report one.
    retire_branch(&repo, "agent/logs", Some(&wt.to_string_lossy())).unwrap();

    let (wt, _, _) = branch(&repo, "notes", "n.txt");
    std::fs::create_dir_all(wt.join(".letibot/notes")).unwrap();
    std::fs::write(wt.join(".letibot/notes/a.md"), "mine\n").unwrap();
    std::fs::write(wt.join(".letibot/delivery-log.jsonl"), "{}\n").unwrap();
    let kept = retire_branch(&repo, "agent/notes", Some(&wt.to_string_lossy())).unwrap_err();
    assert!(kept.contains(".letibot/notes/a.md"), "{kept}");
    assert!(!kept.contains("delivery-log"), "{kept}");
    assert!(wt.exists());
}

#[test]
fn only_a_file_directly_under_letibot_is_a_daemon_leftover() {
    assert!(daemon_leftover(".letibot/delivery-log.jsonl"));
    assert!(daemon_leftover("\".letibot/x.jsonl\""));
    // the daemon writes more than logs there, and none of it is the child's work.
    assert!(daemon_leftover(".letibot/head.toml"));
    assert!(daemon_leftover(".letibot/monitors.db-journal"));
    // A SUBDIRECTORY is the project's - the plugin layers and the notes are files a model wrote.
    assert!(!daemon_leftover(".letibot/notes/a.jsonl"));
    assert!(!daemon_leftover(".letibot/notes/a.md"));
    assert!(!daemon_leftover(".letibot/plugins/plan/plugin.toml"));
    assert!(!daemon_leftover("src/x.jsonl"));
}

/// One host, one owner, whatever the URL's spelling.
#[test]
fn a_remote_names_its_host_and_owner() {
    let want = Some(("github.com".to_string(), "stroppy-io".to_string()));
    assert_eq!(
        remote_owner("https://github.com/stroppy-io/stroppy.git"),
        want
    );
    assert_eq!(remote_owner("git@github.com:stroppy-io/stroppy.git"), want);
    assert_eq!(
        remote_owner("ssh://git@github.com/Stroppy-IO/website"),
        want
    );
    assert_eq!(remote_owner("/srv/git/stroppy.git"), None);
    assert_eq!(
        remote_owner("https://github.com/stroppy-io"),
        None,
        "no repository segment"
    );
}

/// A folder of one org's repositories is one project; a folder of unrelated ones is not.
#[test]
fn a_folder_is_one_project_when_its_repositories_share_an_owner() {
    let root = letibot_sessionlog::testing::scratch_root().join(format!(
        "letibot-repos-of-{}-{}",
        std::process::id(),
        letibot_sessionlog::registry::now_ms()
    ));
    let repo = |dir: &Path, url: Option<&str>| {
        std::fs::create_dir_all(dir).unwrap();
        git(dir, &["init", "-q"]).unwrap();
        if let Some(u) = url {
            git(dir, &["remote", "add", "origin", u]).unwrap();
        }
    };
    let org = root.join("stroppy-io");
    repo(
        &org.join("stroppy"),
        Some("git@github.com:stroppy-io/stroppy.git"),
    );
    repo(
        &org.join("website"),
        Some("https://github.com/stroppy-io/stroppy-io.github.io"),
    );
    let got: Vec<String> = repos_of_workspace(&org)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(got, ["stroppy", "website"]);

    let mixed = root.join("Projects");
    repo(
        &mixed.join("peerdb"),
        Some("https://github.com/peerdb-io/peerdb.git"),
    );
    repo(
        &mixed.join("letim"),
        Some("https://github.com/deadtrickster/letim.git"),
    );
    assert!(
        repos_of_workspace(&mixed).is_empty(),
        "mixed owners are no project"
    );

    let bare = root.join("scratch");
    repo(&bare.join("a"), None);
    repo(&bare.join("b"), None);
    assert!(
        repos_of_workspace(&bare).is_empty(),
        "no remote, no owner, no project"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A github url becomes the https one `gh`'s helper answers for, whatever spelling it arrived in -
/// and another host is not translated. The forms below are the ones a clone, a `--push` url and a
/// forwarded agent actually write.
#[test]
fn a_github_url_becomes_the_https_one_gh_answers_for() {
    for (url, want) in [
        (
            "git@github.com:deadtrickster/letibot.git",
            Some("https://github.com/deadtrickster/letibot.git"),
        ),
        (
            "git@github.com:deadtrickster/letibot",
            Some("https://github.com/deadtrickster/letibot.git"),
        ),
        (
            "ssh://git@github.com/deadtrickster/letibot.git",
            Some("https://github.com/deadtrickster/letibot.git"),
        ),
        (
            "ssh://git@github.com:22/deadtrickster/letibot.git",
            Some("https://github.com/deadtrickster/letibot.git"),
        ),
        (
            "  git@github.com:o/r.git  ",
            Some("https://github.com/o/r.git"),
        ),
        // An https remote is a github remote too: it is not translated, but it is not "nothing"
        // either - which is what let an inherited helper answer it (see [`push`]).
        (
            "https://github.com/deadtrickster/letibot.git",
            Some("https://github.com/deadtrickster/letibot.git"),
        ),
        (
            "https://github.com/deadtrickster/letibot",
            Some("https://github.com/deadtrickster/letibot.git"),
        ),
        (
            "http://github.com/o/r.git",
            Some("https://github.com/o/r.git"),
        ),
        (
            "https://token@github.com/o/r.git",
            Some("https://github.com/o/r.git"),
        ),
        ("git@gitlab.com:o/r.git", None),
        ("https://gitlab.com/o/r.git", None),
        ("/Users/dead/Projects/letibot/letibot", None),
        ("git@github.com:", None),
    ] {
        assert_eq!(github_https(url).as_deref(), want, "{url}");
    }
}

// ===== A reviewer's clone: one tree per ATTEMPT =====

/// Two clones of one row never share a path, and neither fails.
#[test]
fn two_clones_of_one_row_never_share_a_path_and_neither_fails() {
    let dir = TempDir::new("clone-race");
    let repo = repo(&dir.0);
    let (_wt, _base, head) = branch(&repo, "the-work", "b.txt");
    let clones = dir.0.join("letibot-review-clones");
    let stem = clones.join("review-the-review");
    for round in 0..3 {
        let threads: Vec<_> = (0..2)
            .map(|n| {
                let (repo, stem, head) = (repo.clone(), stem.clone(), head.clone());
                std::thread::spawn(move || {
                    let said = clone_branch(&repo, "agent/the-work", &head, &stem);
                    (n, said)
                })
            })
            .collect();
        let mut trees = Vec::new();
        for t in threads {
            let (n, said) = t.join().expect("the clone thread");
            trees.push(said.unwrap_or_else(|e| panic!("clone {n} of round {round} failed: {e}")));
        }
        assert_ne!(
            trees[0], trees[1],
            "round {round}: two attempts never share one tree"
        );
        for tree in &trees {
            assert!(
                tree.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("review-the-review-"),
                "round {round}: the row's stem, then the attempt's own token: {}",
                tree.display()
            );
            assert_eq!(sh(tree, &["rev-parse", "HEAD"]), head, "round {round}");
            assert_eq!(
                sh(tree, &["status", "--porcelain"]),
                "",
                "round {round}: a complete clone, not a half-written one"
            );
            assert!(tree.join("b.txt").exists(), "round {round}");
        }
        // Nothing half-made is left beside them: the clone is renamed into place.
        let names: Vec<String> = std::fs::read_dir(&clones)
            .expect("the clone directory")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|n| n.ends_with(".tmp")),
            "round {round}: no clone being made is left behind: {names:?}"
        );
    }
}

/// A second attempt gets its own tree and leaves the first one alone: a re-seat must not touch what
/// the previous reviewer is standing in, and the new reviewer must not inherit its leftovers.
#[test]
fn a_second_clone_gets_its_own_tree_and_leaves_the_first_alone() {
    let dir = TempDir::new("clone-second");
    let repo = repo(&dir.0);
    let (_wt, _base, head) = branch(&repo, "the-work", "b.txt");
    let stem = dir
        .0
        .join("letibot-review-clones")
        .join("review-the-review");
    let first = clone_branch(&repo, "agent/the-work", &head, &stem).expect("the first clone");
    std::fs::write(first.join("scratch.txt"), "left by a reviewer\n").expect("a file in the tree");
    let second = clone_branch(&repo, "agent/the-work", &head, &stem).expect("the second clone");
    assert_ne!(first, second, "a second attempt is a second tree");
    assert!(
        first.join("scratch.txt").exists(),
        "the tree the first reviewer worked in is untouched: {}",
        first.display()
    );
    assert!(
        !second.join("scratch.txt").exists(),
        "and the second reviewer's tree is a fresh clone, not the first one's leftovers"
    );
    assert_eq!(sh(&second, &["rev-parse", "HEAD"]), head);
    assert_eq!(sh(&second, &["status", "--porcelain"]), "");
}

/// A clone that cannot be made leaves nothing behind - no tree, no `.tmp` for the sweep to have to
/// reason about, and nothing for the next attempt to trip over.
#[test]
fn a_clone_that_fails_leaves_no_tree_and_no_debris() {
    let dir = TempDir::new("clone-fails");
    let repo = repo(&dir.0);
    let (_wt, _base, head) = branch(&repo, "the-work", "b.txt");
    let clones = dir.0.join("letibot-review-clones");
    let stem = clones.join("review-the-review");
    let said = clone_branch(&repo, "agent/no-such-branch", &head, &stem)
        .expect_err("a branch that is not there cannot be cloned");
    assert!(
        said.contains("git clone of `agent/no-such-branch`"),
        "{said}"
    );
    let names: Vec<String> = std::fs::read_dir(&clones)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(names.is_empty(), "and no debris beside it: {names:?}");
}

// ===== The proof a deletion needs =====

/// The proof is three-valued, and `None` from `rev_parse` is two of them. The resource
/// sweep read one `Option` as permission - a `None` meant *may go*, and a worktree was
/// removed with it.
#[test]
fn a_ref_git_cannot_read_is_not_a_ref_that_is_gone() {
    let dir = TempDir::new("proof-three");
    let repo = repo(&dir.0);
    let (_wt, _base, head) = branch(&repo, "prov", "p.txt");
    let what = "the branch `agent/prov`";

    // On the target: the branch was merged.
    sh(&repo, &["merge", "--ff-only", "agent/prov"]);
    assert_eq!(ref_proof(&repo, "agent/prov", "main", what), Proof::On);
    // Not on the target: one commit of its own.
    let (_wt2, _base2, head2) = branch(&repo, "prov2", "p2.txt");
    let what2 = "the branch `agent/prov2`";
    match ref_proof(&repo, "agent/prov2", "main", what2) {
        Proof::Unproven(kind, why) => {
            assert_eq!(kind, "carries");
            assert!(
                why.contains("carries 1 commit") && why.contains("agent/prov2"),
                "{why}"
            );
        }
        other => panic!("an unmerged branch is not permission: {other:?}"),
    }
    // Not there at all: permission, because it holds no commit.
    assert_eq!(
        ref_proof(&repo, "agent/never-existed", "main", what),
        Proof::Gone
    );
    // A repository git cannot read is NOT `Gone` - this is the one that must not take a tree with it.
    // `show-ref` exits 128 here and `rev-parse` answers `None`, and the two are different facts.
    let not_a_repo = dir.0.join("not-a-repository");
    std::fs::create_dir_all(&not_a_repo).unwrap();
    assert_eq!(
        branch_head(&not_a_repo, "agent/prov"),
        None,
        "the one-option answer"
    );
    match ref_proof(&not_a_repo, "agent/prov", "main", what) {
        Proof::Unproven(kind, why) => {
            assert_eq!(kind, "unreadable");
            assert!(why.contains("could not be told"), "{why}");
        }
        other => panic!("a repository git cannot read is not permission: {other:?}"),
    }
    // And the same proof about a worktree's own HEAD, which is what `remove_worktree` is
    // unrecoverable for: this one is on the target, the unmerged one is not.
    assert_eq!(
        commit_proof(&repo, &head, "main", "the worktree's HEAD"),
        Proof::On
    );
    assert!(matches!(
        commit_proof(&repo, &head2, "main", "the worktree's HEAD"),
        Proof::Unproven("carries", _)
    ));
    // A tree git cannot read is not a tree with no commits in it.
    assert!(head_of(&not_a_repo).is_err());
}

// ===== The replay: the branch's own commits, and nothing else =====

/// A rewritten target must not be replayed onto itself. `main` is rebuilt from an older commit, so
/// `merge-base(branch, main)` is a commit on the OLD main, and a plain `git rebase main` replays the
/// old main's commits as well as the branch's one. `--onto <main> <the fork>` replays exactly one.
#[test]
fn a_branch_with_one_commit_on_a_rewritten_main_replays_its_one() {
    let dir = TempDir::new("rebase-rewritten");
    let repo = repo(&dir.0);
    commit(&repo, "a.txt", "old main one\n", "old main: a.txt says one");
    let old_tip = commit(&repo, "a.txt", "old main two\n", "old main: a.txt says two");
    // The branch: cut from the tip as it was, one commit, in a file of its own.
    let (_wt, base, head) = branch(&repo, "one", "one.txt");
    assert_eq!(base, old_tip, "cut from the tip as it was");
    // The rewrite: main is rebuilt from the commit under the old main's two, and says something
    // else in `a.txt`, so neither old commit is on it any more.
    let root = sh(&repo, &["rev-parse", "HEAD~2"]);
    sh(&repo, &["reset", "--hard", &root]);
    let new_tip = commit(
        &repo,
        "a.txt",
        "rewritten\n",
        "rewritten main: a.txt says rewritten",
    );
    assert!(
        !is_ancestor(&repo, &old_tip, &new_tip).unwrap(),
        "the old tip is nobody's ancestor now"
    );
    let lwt = landing_worktree_in(&dir.0.join("landing"), &repo, &new_tip).unwrap();
    // The base the row recorded, as the review row carries it.
    let rebased = rebase_in(
        &lwt,
        &head,
        &new_tip,
        "main",
        &[String::new(), base.clone()],
    )
    .expect("the branch's own commit replays");
    assert_eq!(
        commits_over(&lwt, &new_tip, &rebased),
        Ok(1),
        "one commit, not the old main's two as well"
    );
    assert_eq!(
        sh(
            &lwt,
            &["log", "--format=%s", &format!("{new_tip}..{rebased}")]
        ),
        "work on one"
    );
    assert_eq!(
        std::fs::read_to_string(lwt.join("a.txt")).unwrap(),
        "rewritten\n",
        "the branch did not resurrect the old main's line"
    );
    assert_eq!(
        std::fs::read_to_string(lwt.join("one.txt")).unwrap(),
        "one\n"
    );
    // The patches are the branch's, before and after.
    let rd = sh(
        &lwt,
        &[
            "range-diff",
            "--no-color",
            &format!("{base}..{head}"),
            &format!("{new_tip}..{rebased}"),
        ],
    );
    assert!(
        !rd.is_empty() && rd.lines().all(|l| l.split_whitespace().nth(2) == Some("=")),
        "range-diff must say every patch is the same: {rd}"
    );
    assert!(
        patches_unchanged(&lwt, (&base, &head), (&new_tip, &rebased)).is_ok(),
        "the code path agrees"
    );
}

/// The reflog alone finds the base once nothing else does - the same branch with no recorded base
/// `main`'s reflog still names the tip it pointed at, which is the fork.
#[test]
fn a_rewritten_main_is_asked_for_the_tip_it_used_to_point_at() {
    let dir = TempDir::new("rebase-reflog");
    let repo = repo(&dir.0);
    let old_tip = commit(&repo, "a.txt", "old main\n", "old main: a.txt says old");
    let (_wt, base, head) = branch(&repo, "log", "log.txt");
    assert_eq!(base, old_tip);
    let root = sh(&repo, &["rev-parse", "HEAD~1"]);
    sh(&repo, &["reset", "--hard", &root]);
    let new_tip = commit(&repo, "a.txt", "rewritten\n", "rewritten main");
    let lwt = landing_worktree_in(&dir.0.join("landing"), &repo, &new_tip).unwrap();
    // Nothing recorded: the row has no `onto_sha` and the review no `base_sha`.
    let rebased = rebase_in(&lwt, &head, &new_tip, "main", &[]).expect("the reflog names the base");
    assert_eq!(commits_over(&lwt, &new_tip, &rebased), Ok(1));
}

/// A branch that merged the old main into itself replays its own three commits and no others. The
/// commits those merges brought in are not the branch's: `--onto <main> <fork>` would replay them too
/// and conflict in `m.txt`, so the branch's own list is replayed one commit at a time.
#[test]
fn a_branch_that_merged_the_old_main_in_replays_only_its_three_commits() {
    let dir = TempDir::new("rebase-merged");
    let repo = repo(&dir.0);
    let root = sh(&repo, &["rev-parse", "main"]);
    commit(&repo, "m.txt", "1\n", "old main 1");
    let (wt, base, _head) = branch(&repo, "three", "b1.txt");
    commit(&repo, "m.txt", "1\n2\n", "old main 2");
    sh(&wt, &["merge", "--no-edit", "main"]);
    commit(&wt, "b2.txt", "b2\n", "B2");
    commit(&repo, "m.txt", "1\n2\n3\n", "old main 3");
    sh(&wt, &["merge", "--no-edit", "main"]);
    let head = commit(&wt, "b3.txt", "b3\n", "B3");
    // The rewrite: main starts again from the base, and `m.txt` says something of its own.
    sh(&repo, &["reset", "--hard", &root]);
    let new_tip = commit(&repo, "m.txt", "rewritten\n", "rewritten main");
    let lwt = landing_worktree_in(&dir.0.join("landing"), &repo, &new_tip).unwrap();
    let rebased = rebase_in(
        &lwt,
        &head,
        &new_tip,
        "main",
        &[String::new(), base.clone()],
    )
    .expect("its own three replay");
    assert_eq!(
        commits_over(&lwt, &new_tip, &rebased),
        Ok(3),
        "three, not the old main's commits the merges brought in"
    );
    assert_eq!(
        sh(
            &lwt,
            &["log", "--format=%s", &format!("{new_tip}..{rebased}")]
        ),
        "B3\nB2\nwork on three"
    );
    // range-diff says the branch's patches are the same. The only patches it does not find on the
    // other side are the old main's, which came in with the merges and are not the branch's to
    // replay; every patch it does find is `=`, and none was invented.
    let rd = sh(
        &lwt,
        &[
            "range-diff",
            "--no-color",
            &format!("{base}..{head}"),
            &format!("{new_tip}..{rebased}"),
        ],
    );
    let marks: Vec<Option<&str>> = rd.lines().map(|l| l.split_whitespace().nth(2)).collect();
    assert!(
        marks.iter().all(|m| matches!(m, Some("=") | Some("<"))),
        "no patch changed and none was added: {rd}"
    );
    assert_eq!(
        marks.iter().filter(|m| **m == Some("=")).count(),
        3,
        "the branch's three patches are the same: {rd}"
    );
    assert!(patches_unchanged(&lwt, (&base, &head), (&new_tip, &rebased)).is_ok());
}

/// A base nobody remembers is said, not guessed. With the row recording nothing and the target's
/// reflog gone, the branch's own commit cannot be told from the ones it sits on - so the row gets a
/// sentence a person can act on, and the landing tree is left where it was rather than half-rebased.
#[test]
fn a_branch_whose_base_nobody_remembers_is_refused_in_words() {
    let dir = TempDir::new("rebase-lost-base");
    let repo = repo(&dir.0);
    let (_wt, base, head) = branch(&repo, "lost", "lost.txt");
    let root = sh(&repo, &["rev-parse", "main"]);
    sh(&repo, &["reset", "--hard", &root]);
    let new_tip = commit(&repo, "a.txt", "rewritten\n", "rewritten main");
    let lwt = landing_worktree_in(&dir.0.join("landing"), &repo, &new_tip).unwrap();
    // The reflog is the only thing that could still name the base, and this repository has none.
    std::fs::remove_dir_all(repo.join(".git/logs")).unwrap();
    let e = rebase_in(&lwt, &head, &new_tip, "main", &[]).expect_err("no base, no guess");
    let said = e.sentence("agent/lost", "main", &new_tip);
    assert!(
        said.contains("could not find the branch's own base"),
        "{said}"
    );
    assert!(said.contains("rebase it by hand"), "{said}");
    assert!(!said.contains("does not rebase"), "not a conflict: {said}");
    assert_eq!(sh(&lwt, &["rev-parse", "HEAD"]), new_tip, "nothing ran");
    assert_eq!(sh(&lwt, &["status", "--porcelain"]), "", "and no debris");
    let _ = base;
}
/// A github remote is pushed on gh's helper by name, in both forms, with the inherited helper list
/// cleared first - an empty `credential.helper` is what makes the named one the one asked. A remote
/// that is not github, or a `gh` that is not logged in, keeps git's own argv and names no helper.
#[test]
fn a_github_push_names_ghs_helper_and_clears_the_inherited_ones() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let refspec = format!("{sha}:refs/heads/main");
    for url in [
        "git@github.com:o/r.git",
        "ssh://git@github.com/o/r.git",
        "https://github.com/o/r.git",
        "https://github.com/o/r",
    ] {
        let plan = push_plan(url, "main", sha, true);
        assert_eq!(
            plan.args,
            [
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!gh auth git-credential",
                "push",
                "https://github.com/o/r.git",
                refspec.as_str(),
            ],
            "{url}"
        );
        assert!(plan.gh, "{url}");
    }

    // The failure row a person reads keeps the helper as ONE word, not three.
    let plan = push_plan("git@github.com:o/r.git", "main", sha, true);
    let rendered: Vec<&str> = plan.args.iter().map(String::as_str).collect();
    assert!(
        words(&rendered).contains("-c 'credential.helper=!gh auth git-credential'"),
        "{}",
        words(&rendered)
    );

    for (url, gh) in [
        ("git@github.com:o/r.git", false),
        ("https://github.com/o/r.git", false),
        ("git@gitlab.com:o/r.git", true),
        ("/srv/git/o/r.git", true),
    ] {
        let plan = push_plan(url, "main", sha, gh);
        assert_eq!(
            plan.args,
            ["push", "origin", refspec.as_str()],
            "{url} gh={gh}"
        );
        assert!(!plan.gh, "{url} gh={gh}");
    }
}

/// The row's sentence says whose credential answered - a push on gh's credential reads differently
/// from one on git's own, and a refusal keeps git's words AND the fact that gh answered, so "no
/// access for this account" is not read as "no credential at all".
#[test]
fn the_pushes_sentence_says_whose_credential_answered() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let on_gh = push_plan("git@github.com:o/r.git", "main", sha, true);
    let on_git = push_plan("git@github.com:o/r.git", "main", sha, false);

    let gh = pushed_said(sha, "main", &on_gh);
    let own = pushed_said(sha, "main", &on_git);
    assert!(gh.contains("gh's credential"), "{gh}");
    assert!(gh.contains("!gh auth git-credential"), "{gh}");
    assert!(!own.contains("gh"), "{own}");
    assert!(own.contains("git's own config"), "{own}");
    assert_ne!(gh, own);

    let refused = failed_said("git push origin main: remote: Permission denied", &on_gh);
    assert!(
        refused.contains("remote: Permission denied"),
        "git's own words are kept: {refused}"
    );
    assert!(refused.contains("gh's"), "{refused}");
    assert!(refused.contains("not a missing credential"), "{refused}");
    assert_eq!(
        failed_said("remote: Permission denied", &on_git),
        "remote: Permission denied",
        "a plain git push's refusal is git's words, unchanged"
    );
}

/// A push git rejected because origin moved says so in git's own words and names no credential:
/// only an authentication failure is about the account gh is logged in as.
#[test]
fn a_rejected_push_is_classified_by_gits_words() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let on_gh = push_plan("git@github.com:o/r.git", "main", sha, true);
    for moved in [
        " ! [rejected]        0123456 -> main (fetch first)\nerror: failed to push some refs",
        " ! [rejected]        0123456 -> main (non-fast-forward)\nerror: failed to push some refs",
    ] {
        assert_eq!(push_refusal(moved), PushRefusal::OriginMoved, "{moved}");
        let said = failed_said(moved, &on_gh);
        assert!(said.contains(moved), "git's own words are kept: {said}");
        assert!(said.contains("origin moved"), "{said}");
        assert!(!said.contains("credential"), "{said}");
    }
    for denied in [
        "remote: Permission to o/r.git denied to someone.\nfatal: unable to access: 403",
        "remote: Invalid username or password.\nfatal: Authentication failed for 'https://github.com/o/r.git/'",
        "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
    ] {
        assert_eq!(push_refusal(denied), PushRefusal::Auth, "{denied}");
        assert!(failed_said(denied, &on_gh).contains("gh's"), "{denied}");
    }
    let other = "fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host";
    assert_eq!(push_refusal(other), PushRefusal::Other);
    assert_eq!(
        failed_said(other, &on_gh),
        other,
        "neither moved nor denied: git's words"
    );
}

/// The old push still runs: a remote that is not github goes to `origin` on git's own credential and
/// the sentence says so - and a repository with no `origin` says that instead. A local bare
/// repository, so nothing leaves the box.
#[test]
fn a_remote_that_is_not_github_is_pushed_to_origin() {
    let dir = TempDir::new("push-plain");
    let repo = repo(&dir.0);
    let bare = dir.0.join("origin.git");
    sh(
        &dir.0,
        &["init", "-q", "--bare", "-b", "main", "origin.git"],
    );
    sh(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]);
    let sha = sh(&repo, &["rev-parse", "main"]);
    match push(&repo, "main", &sha) {
        Pushed::Yes(s) => {
            assert!(s.contains("git's own config"), "{s}");
            assert!(!s.contains("gh"), "{s}");
            assert_eq!(
                sh(&bare, &["rev-parse", "main"]),
                sha,
                "the branch is there"
            );
        }
        other => panic!("{other:?}"),
    }

    sh(&repo, &["remote", "remove", "origin"]);
    assert_eq!(push(&repo, "main", &sha), Pushed::NoRemote);
}

/// The debris nothing else reaps: a registration for a missing directory (locked or not) and a directory under the worktrees home whose `.git` names a missing gitdir go on a sweep.
/// A live tree (dirty included) and another checkout's live worktree stay, as does a tree newer than the grace window.
#[test]
fn the_worktree_sweep_takes_the_debris_and_keeps_the_living() {
    let dir = TempDir::new("worktree-sweep");
    let repo = repo(&dir.0);
    let home = repo.join(".claude").join("worktrees");
    std::fs::create_dir_all(&home).unwrap();
    let add = |name: &str| {
        let wt = home.join(name);
        sh(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                &wt.to_string_lossy(),
                "-b",
                &format!("agent/{name}"),
                "main",
            ],
        );
        wt
    };
    let live = add("agent-live");
    // Uncommitted work: the sweep has no business in a tree that is there.
    std::fs::write(live.join("a.txt"), "uncommitted\n").unwrap();
    let gone = add("agent-gone");
    std::fs::remove_dir_all(&gone).unwrap();
    let locked = add("agent-locked");
    sh(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "a build is in it",
            &locked.to_string_lossy(),
        ],
    );
    std::fs::remove_dir_all(&locked).unwrap();
    // Another checkout's worktree, alive, under this repository's folder.
    let under = dir.0.join("elsewhere");
    std::fs::create_dir_all(&under).unwrap();
    let other = crate::mergequeue::serve::tests::repo(&under);
    let elsewhere = home.join("agent-elsewhere");
    sh(
        &other,
        &[
            "worktree",
            "add",
            "-q",
            &elsewhere.to_string_lossy(),
            "-b",
            "agent/elsewhere",
            "main",
        ],
    );
    // A tree whose registration is gone: a child of a checkout that is not there any more.
    let orphan = home.join("agent-a1b2c3d4");
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(
        orphan.join(".git"),
        "gitdir: /nowhere/checkout/.git/worktrees/agent-a1b2c3d4\n",
    )
    .unwrap();
    std::fs::write(orphan.join("work.txt"), "the dead child's notes\n").unwrap();

    // The first sweep takes the registrations - a lock over a directory that is not there is one
    // over nothing - and leaves the tree that may be a child's mid-spawn.
    let now = std::time::SystemTime::now();
    let first = reap_worktrees(&repo, now, &|_| None).unwrap();
    let mut pruned = first.pruned.clone();
    pruned.sort();
    assert_eq!(
        pruned,
        vec![gone.display().to_string(), locked.display().to_string()],
        "{first:?}"
    );
    let listed = sh(&repo, &["worktree", "list", "--porcelain"]);
    assert!(!listed.contains("agent-gone"), "{listed}");
    assert!(!listed.contains("agent-locked"), "{listed}");
    assert!(orphan.exists(), "a tree younger than the grace stays");
    assert!(
        first
            .kept
            .iter()
            .any(|(k, _)| k.ends_with("agent-a1b2c3d4")),
        "{first:?}"
    );

    // An hour later, still in use: kept and said.
    let busy = reap_worktrees(
        &repo,
        now + std::time::Duration::from_secs(60 * 60),
        &|d: &Path| (d == orphan).then(|| "pid 7 (sleep) has its cwd in it".to_string()),
    )
    .unwrap();
    assert!(orphan.exists(), "a tree in use is not removed");
    assert!(busy.orphans.is_empty(), "{busy:?}");
    assert_eq!(busy.in_use.len(), 1, "{busy:?}");
    assert!(busy.words().contains("in use: pid 7"), "{}", busy.words());

    // An hour later it is nobody's: the sweep takes it, and only it.
    let later = reap_worktrees(
        &repo,
        now + std::time::Duration::from_secs(60 * 60),
        &|_| None,
    )
    .unwrap();
    assert!(later.pruned.is_empty(), "{later:?}");
    assert_eq!(later.orphans.len(), 1, "{later:?}");
    assert!(
        later.orphans[0].starts_with(&orphan.display().to_string())
            && later.orphans[0].contains("not there"),
        "the log line names the tree and the registration it lost: {later:?}"
    );
    assert!(!orphan.exists());
    assert_eq!(
        std::fs::read_to_string(live.join("a.txt")).unwrap(),
        "uncommitted\n",
        "a live tree's work is not the sweep's"
    );
    assert!(
        elsewhere.join(".git").exists(),
        "another checkout's live worktree stays"
    );
}

/// A checkout with a local change under the landing makes `follow_checkouts` refuse before any
/// checkout moves.
#[test]
fn a_dirty_checkout_stops_every_checkout_from_following() {
    let dir = TempDir::new("follow-dirty");
    let repo = repo(&dir.0);
    let old = sh(&repo, &["rev-parse", "main"]);
    let second = dir.0.join("second");
    sh(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "--force",
            &second.to_string_lossy(),
            "main",
        ],
    );
    let (_wt, _base, new) = branch(&repo, "x", "a.txt");
    // The landing moves the ref only; the checkouts still hold `old`'s files.
    update_ref_cas(&repo, "main", &new, &old).unwrap();
    std::fs::write(second.join("a.txt"), "local edit\n").unwrap();
    let err = follow_checkouts(&repo, "main", &old, &new).unwrap_err();
    assert!(err.contains("local changes overlap"), "{err}");
    assert!(err.contains("a.txt"), "{err}");
    assert!(
        !repo.join("x.txt").exists() && !repo.join("a.txt").to_string_lossy().is_empty(),
        "the clean checkout did not move before the refusal"
    );
    // A clean pair follows.
    std::fs::write(second.join("a.txt"), "one\n").unwrap();
    follow_checkouts(&repo, "main", &old, &new).unwrap();
}

fn folder(name: &str, repos: &[&str]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("hr-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    for r in repos {
        std::fs::create_dir_all(d.join(r).join(".git")).unwrap();
    }
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A fake home never adopts a child repository, one or several; a plain folder with one still
/// does, and the `[project] repository = false` key turns that off.
#[test]
fn home_adopts_no_child_repository() {
    let one = folder("home-one", &[".emacs.d"]);
    let many = folder("home-many", &[".emacs.d", "dots"]);
    for home in [&one, &many] {
        // The home is NAMED to the reader, not written to the process: `HOME` belongs to every
        // test in this binary, and a session another test opened resolves `providers.toml`
        // through it and follows whatever it finds there.
        assert_eq!(repo_of_workspace_in(home, Some(home)), None);
        assert!(repos_of_workspace_in(home, Some(home)).is_empty());
    }
    let other = folder("other-one", &["proj"]);
    // The adopted child is answered in its canonical form, as a checkout is named everywhere else;
    // `/var` is a link to `private/var` on a Mac, so the two spellings differ under a
    // `/var/folders` TMPDIR - which is every Mac's.
    assert_eq!(
        repo_of_workspace(&other),
        Some(std::fs::canonicalize(other.join("proj")).unwrap())
    );
    std::fs::write(
        other.join("leticode.toml"),
        "[project]\nrepository = false\n",
    )
    .unwrap();
    assert_eq!(repo_of_workspace(&other), None);
    assert!(repos_of_workspace(&other).is_empty());
}

/// The id binds the change a reviewer approved, and whitespace is part of the change: two branches
/// whose one commit differs only by a space inside a command are two changes, not one rebased.
#[test]
fn a_whitespace_change_after_approval_is_not_the_approved_patch() {
    let dir = TempDir::new("patch-id");
    let repo = repo(&dir.0);
    let tip = sh(&repo, &["rev-parse", "main"]);
    // The same file, one space apart, on two branches of their own.
    let (wt, _, head) = branch(&repo, "script", "s.sh");
    std::fs::write(wt.join("s.sh"), "rm -rf \"$D\"/tmp\n").unwrap();
    sh(&wt, &["add", "-A"]);
    sh(&wt, &["commit", "-q", "-m", "the script"]);
    let tight = sh(&wt, &["rev-parse", "HEAD"]);

    let loose_wt = dir.0.join("wt-loose");
    sh(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent/loose",
            &loose_wt.to_string_lossy(),
            &tip,
        ],
    );
    std::fs::write(loose_wt.join("s.sh"), "rm -rf \"$D\"/ tmp\n").unwrap();
    sh(&loose_wt, &["add", "-A"]);
    sh(&loose_wt, &["commit", "-q", "-m", "the script"]);
    let loose = sh(&loose_wt, &["rev-parse", "HEAD"]);

    let a = change_id(&repo, &tip, &tight).unwrap();
    let b = change_id(&repo, &tip, &loose).unwrap();
    assert_ne!(
        a, b,
        "a space inside the command is not the change that was judged"
    );

    // And the same commit on a moved base is still the same change: that is what a rebase is.
    commit(&repo, "moved.txt", "x\n", "main moves");
    let moved = sh(&repo, &["rev-parse", "main"]);
    sh(&wt, &["rebase", "-q", &moved]);
    let rebased = sh(&wt, &["rev-parse", "HEAD"]);
    assert_eq!(
        change_id(&repo, &moved, &rebased).unwrap(),
        a,
        "the rebased commit carries the change the reviewer read"
    );
    let _ = head;
}

/// The two rungs of *is this work on the target?* - the commit on it, and the patches on it under
/// other commits - held together: wherever ancestry says yes, the patch count says zero, and a
/// target carrying the same patches under new shas is the case only the second one sees.
#[test]
fn the_patch_check_agrees_with_ancestry_and_sees_a_merge_that_rewrote_the_shas() {
    let dir = TempDir::new("cherry");
    let repo = repo(&dir.0);
    let (wt, _, _) = branch(&repo, "ch", "ch.txt");
    let two = commit(&wt, "ch2.txt", "two\n", "work on ch, again");
    let before = sh(&repo, &["rev-parse", "main"]);
    assert_eq!(
        unlanded_patches(&repo, &before, &two).unwrap(),
        2,
        "nothing of the branch is on the target yet"
    );
    assert!(
        !is_ancestor(&repo, &two, &before).unwrap(),
        "and the commit is not an ancestor either"
    );

    // The common case: a `--no-ff` merge puts the commits themselves on the target.
    sh(
        &repo,
        &["merge", "-q", "--no-ff", "-m", "merge ch", "agent/ch"],
    );
    let merged = sh(&repo, &["rev-parse", "main"]);
    assert!(
        is_ancestor(&repo, &two, &merged).unwrap(),
        "the tip is on it"
    );
    assert_eq!(
        unlanded_patches(&repo, &merged, &two).unwrap(),
        0,
        "and the patch count agrees with ancestry wherever ancestry holds"
    );

    // The case only the patch check sees: the work on the target under new shas. The target is
    // moved first, so the replay has a parent the branch's own base is not - two commits with one
    // parent, tree, message and second are ONE commit object, and that is no rebase at all.
    let (wt2, _, head2) = branch(&repo, "rb", "rb.txt");
    let last2 = commit(&wt2, "rb2.txt", "again\n", "work on rb, again");
    commit(&repo, "moved.txt", "x\n", "main moves");
    sh(&repo, &["cherry-pick", &head2, &last2]);
    let picked = sh(&repo, &["rev-parse", "main"]);
    assert!(
        !is_ancestor(&repo, &last2, &picked).unwrap(),
        "a cherry-pick leaves the branch's own sha off the target"
    );
    assert_eq!(
        unlanded_patches(&repo, &picked, &last2).unwrap(),
        0,
        "but every patch of it is there, so the branch owes the target nothing"
    );
}

/// A repository with one commit on `name`, and no other branch.
fn plain_repo(under: &Path, name: &str) -> PathBuf {
    let repo = under.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", name]);
    letibot_tools::testing::repo_config(&repo);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    sh(&repo, &["add", "."]);
    sh(&repo, &["commit", "-q", "-m", "base"]);
    std::fs::canonicalize(repo).unwrap()
}

/// The rungs are unchanged: `main`, else `master`, else the checkout's own `HEAD` - the reader
/// the cache sits in front of, tested apart from it.
#[test]
fn the_default_targets_rungs_are_main_then_master_then_the_checkouts_head() {
    let dir = TempDir::new("default-rungs");
    let main = repo(&dir.0);
    assert_eq!(read_default_target(&main).as_deref(), Some("main"));
    let master = plain_repo(&dir.0, "master");
    assert_eq!(read_default_target(&master).as_deref(), Some("master"));
    let trunk = plain_repo(&dir.0, "trunk");
    assert_eq!(read_default_target(&trunk).as_deref(), Some("trunk"));
}

/// [`default_target`] is asked once per repository and kept: a `main` that appears afterwards is
/// not the answer, because a second ask is a `git rev-parse` on every pass of the queue.
#[test]
fn the_default_target_is_asked_once_per_repository() {
    let dir = TempDir::new("default-once");
    let was_master = plain_repo(&dir.0, "master");
    assert_eq!(default_target(&was_master).as_deref(), Some("master"));
    sh(&was_master, &["branch", "main"]);
    assert_eq!(
        default_target(&was_master).as_deref(),
        Some("master"),
        "a second read would answer `main`; the first answer is the one the queue keeps"
    );
    // Another repository is another key, not another process-wide answer.
    let with_main = repo(&dir.0);
    assert_eq!(default_target(&with_main).as_deref(), Some("main"));
}

/// A project that names `[queue] target` is never asked for the repository's default: its answer
/// is the name in its file, in a repository that has no such branch at all.
#[test]
fn a_named_target_is_answered_without_reading_the_repository() {
    let dir = TempDir::new("named-target");
    let repo = plain_repo(&dir.0, "trunk");
    let named = QueueSettings {
        target: Some("release".into()),
        ..Default::default()
    };
    assert_eq!(target_for(&repo, &named).as_deref(), Some("release"));
    assert_eq!(
        target_for(&repo, &QueueSettings::default()).as_deref(),
        Some("trunk"),
        "with no name in the file, the repository's own default still answers"
    );
}

/// A package's worktree, made the way `leticode_start` makes one.
fn package(dir: &TempDir, repo: &Path, owner: &str) -> letibot_tools::lifecycle::Place {
    let places = letibot_tools::lifecycle::Places {
        gc_root: dir.0.join("gc"),
        box_id: "lab2x1".into(),
        settings: Default::default(),
        data_dir: dir.0.join("data"),
        rundir: dir.0.join("run"),
        daemon_logs: dir.0.join("logs"),
        firecode_runs: None,
        firecode_cache: None,
        proc_root: dir.0.join("proc"),
        cgroup_fs: dir.0.join("cg"),
        docker_engine: None,
    };
    letibot_tools::lifecycle::make_worktree(&places, owner, repo, "pkg", repo)
        .expect("the package's worktree")
}

/// The queue's teardown asks a package for the same proof `letibot gc` does: a copy at the
/// package's path is refused, clean or not.
#[test]
fn the_queue_does_not_remove_a_folder_swapped_in_for_a_package() {
    let dir = TempDir::new("package-swapped");
    let repo = repo(&dir.0);
    let made = package(&dir, &repo, "s-21");
    let aside = dir.0.join("aside");
    std::fs::rename(&made.path, &aside).unwrap();
    let copied = std::process::Command::new("cp")
        .arg("-a")
        .arg(&aside)
        .arg(&made.path)
        .status()
        .expect("cp runs");
    assert!(copied.success());

    let kept = retire_branch(&repo, &made.branch, Some(&made.path.to_string_lossy()))
        .expect_err("a swapped folder is not the package");
    assert!(kept.contains("unproven"), "{kept}");
    assert!(made.path.exists(), "and nothing was removed from it");
    assert!(branch_head(&repo, &made.branch).is_some());
}

/// Landing a branch a package had checked out takes the package's tree, and the branch only when
/// letibot created it.
#[test]
fn the_queue_keeps_a_pre_existing_branch_a_package_worked_on() {
    let dir = TempDir::new("package-branch");
    let repo = repo(&dir.0);
    let made = package(&dir, &repo, "s-22");
    let wt = made.path.to_string_lossy().into_owned();
    sh(&repo, &["branch", "topic"]);
    sh(&made.path, &["checkout", "-q", "topic"]);
    let kept = retire_branch(&repo, "topic", Some(&wt)).expect_err("the branch is not ours");
    assert!(kept.contains("topic"), "{kept}");
    assert!(!made.path.exists(), "the package's own tree goes");
    assert!(branch_head(&repo, "topic").is_some());

    // The branch letibot cut for that package goes, with its tree already gone.
    retire_branch(&repo, &made.branch, Some(&wt)).expect("its own branch");
    assert!(branch_head(&repo, &made.branch).is_none());
}
