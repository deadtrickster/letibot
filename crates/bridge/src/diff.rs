//! What the worktree's branch has done, for the reviewer. `leticode_diff` answers the branch,
//! its commits, and the shape of the change, always against the merge base with its base - the
//! upstream, or the branch whose merge base is the newest (`letibot_wire::branch::base`, the one
//! rule every head reads a branch by). The full diff is asked for, never sent by default.

use std::path::Path;
use std::process::Command;

/// One git invocation, trimmed, or `None` when it failed - a branch with no upstream is an
/// ordinary state here and not an error to report.
pub(crate) fn git(worktree: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(worktree)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// The diff, as the tool answers it. `error` is present instead of the fields when the folder is
/// not a repository or has no commits yet - a git failure and an empty diff must not look alike,
/// because one means "nothing to review" and the other means "nobody looked".
pub fn diff(worktree: &Path, full: bool) -> serde_json::Value {
    let Some(branch) = git(worktree, &["rev-parse", "--abbrev-ref", "HEAD"]) else {
        return serde_json::json!({
            "worktree": worktree.display().to_string(),
            "error": "not a git repository, or a repository with no commit yet",
        });
    };
    let (how, base) = match letibot_wire::branch::base(worktree) {
        Ok(base) => (base.from, base.name),
        Err(why) => {
            return serde_json::json!({
                "worktree": worktree.display().to_string(),
                "branch": branch,
                "error": why.sentence(),
            });
        }
    };
    // The merge base is what makes the answer about THIS branch: `git diff main` would
    // show every commit main gained since the fork as work this branch undid.
    let Some(merge_base) = git(worktree, &["merge-base", "HEAD", &base]) else {
        return serde_json::json!({
            "worktree": worktree.display().to_string(),
            "branch": branch,
            "base": base,
            "error": "the branch shares no history with its base",
        });
    };
    let range = format!("{merge_base}..HEAD");
    let log = git(worktree, &["log", "--oneline", &range]).unwrap_or_default();
    let stat = git(worktree, &["diff", "--stat", &merge_base, "HEAD"]).unwrap_or_default();
    let mut out = serde_json::json!({
        "worktree": worktree.display().to_string(),
        "branch": branch,
        "base": base,
        "base_from": how,
        "merge_base": merge_base,
        "log": log,
        "stat": stat,
        "commits": log.lines().filter(|l| !l.trim().is_empty()).count(),
    });
    if full {
        // `--no-color` and no pager: this is read by a program, and a diff wrapped in
        // escape codes is a diff nobody can quote.
        let diff = git(
            worktree,
            &["--no-pager", "diff", "--no-color", &merge_base, "HEAD"],
        )
        .unwrap_or_default();
        out["diff"] = serde_json::Value::String(diff);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder that is not a repository is refused with a sentence, not with an empty
    /// diff: *nothing changed* and *nobody looked* are different answers.
    #[test]
    fn a_folder_that_is_not_a_repository_is_named() {
        let dir = std::env::temp_dir().join(format!("letibot-diff-none-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let out = diff(&dir, false);
        std::fs::remove_dir_all(&dir).ok();
        assert!(out["error"].as_str().is_some(), "{out}");
        assert!(
            out.get("log").is_none(),
            "a failed read has no commits: {out}"
        );
    }

    /// A real branch: two commits on top of `main`, read against the merge base, so the
    /// log names exactly the branch's own work and the stat names its files.
    #[test]
    fn the_branch_is_read_against_the_merge_base() {
        let dir = std::env::temp_dir().join(format!("letibot-diff-repo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-q", "--initial-branch=main"]);
        std::fs::write(dir.join("a.txt"), "one\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the base"]);
        // The base moves on: a commit this branch does not own must not appear as its work.
        run(&["checkout", "-q", "-b", "topic"]);
        std::fs::write(dir.join("b.txt"), "two\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the branch's own work"]);
        run(&["checkout", "-q", "main"]);
        std::fs::write(dir.join("c.txt"), "three\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "somebody else's commit on main"]);
        run(&["checkout", "-q", "topic"]);

        let out = diff(&dir, false);
        let log = out["log"].as_str().unwrap_or_default();
        assert!(log.contains("the branch's own work"), "{out}");
        assert!(
            !log.contains("somebody else's commit"),
            "the base's own commits are not this branch's work: {out}"
        );
        assert!(out["stat"].as_str().unwrap().contains("b.txt"), "{out}");
        assert!(
            out.get("diff").is_none(),
            "the full diff is asked for: {out}"
        );

        // And asked for, it is there and it is the change itself.
        let full = diff(&dir, true);
        let text = full["diff"].as_str().unwrap_or_default();
        assert!(text.contains("+two"), "{full}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A local `main` behind `origin/main` is not the base: the rule picks the branch whose merge
    /// base with `HEAD` is the newest, so the base's own commits stay out of the log. Measured on
    /// lab2x1, where the main checkout's `main` was 539 commits behind `origin/main`.
    #[test]
    fn a_stale_local_main_is_not_the_base() {
        let dir = std::env::temp_dir().join(format!("letibot-diff-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let run = |args: &[&str]| {
            let out = letibot_tools::testing::git(&dir)
                .args(args)
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim_end().to_string()
        };
        run(&["init", "-q", "--initial-branch=main"]);
        std::fs::write(dir.join("a.txt"), "one\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the base"]);
        let stale = run(&["rev-parse", "HEAD"]);
        // main moves on, and is published; then the checkout's own `main` is left where it was.
        std::fs::write(dir.join("c.txt"), "three\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "somebody else's commit on main"]);
        let published = run(&["rev-parse", "HEAD"]);
        run(&["update-ref", "refs/remotes/origin/main", &published]);
        run(&["checkout", "-q", "-b", "topic"]);
        std::fs::write(dir.join("b.txt"), "two\n").expect("write");
        run(&["add", "."]);
        run(&["commit", "-q", "-m", "the branch's own work"]);
        run(&["branch", "-f", "main", &stale]);

        let out = diff(&dir, false);
        assert_eq!(out["base"], "origin/main", "{out}");
        assert_eq!(out["base_from"], "branch");
        assert_eq!(out["merge_base"], published.as_str(), "{out}");
        assert_eq!(out["commits"], 1, "{out}");
        let log = out["log"].as_str().unwrap_or_default();
        assert!(log.contains("the branch's own work"), "{out}");
        assert!(
            !log.contains("somebody else's commit"),
            "the base's own commits are not this branch's work: {out}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
