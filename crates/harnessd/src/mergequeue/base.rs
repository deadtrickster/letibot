//! Where a new package's branch is cut from: the repository's queue target by default, never the
//! HEAD of whatever checkout happens to be open; `head` or a ref is an explicit opt-in.
//!
//! The target is the project's `[queue] target` (else `main`/`master`), fetched from `origin` into
//! `refs/remotes/origin/<target>` when there is one, and falling back to the local branch when
//! there is no remote.

use std::path::Path;

use letibot_tools::git as tgit;

use super::{git, settings};

/// A resolved cut: the commit and the words naming where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub sha: String,
    /// `origin/<target>`, `<target>`, `HEAD of <folder>`, or the ref the caller named.
    pub from: String,
}

/// The words a `base` argument accepts before it is a ref.
pub const TARGET: &str = "target";
pub const HEAD: &str = "head";

/// Resolve the commit a package's branch is cut from.
///
/// `repo` is the repository the branch lives in. `source` is the folder the caller named, whose
/// HEAD `base: head` means. `base` is the argument as given: `None` or `target`, `head`, or a ref.
pub fn resolve(repo: &Path, source: &Path, base: Option<&str>) -> Result<Base, String> {
    let given = base.map(str::trim).filter(|b| !b.is_empty());
    match given {
        None | Some(TARGET) => target_base(repo),
        Some(h) if h.eq_ignore_ascii_case(HEAD) => head_base(repo, source),
        Some(r) => match tgit::rev_parse(repo, r) {
            Some(sha) => Ok(Base {
                sha,
                from: r.to_string(),
            }),
            None => Err(format!(
                "the base `{r}` does not name a commit in {}: pass `target`, `head`, or a ref",
                repo.display()
            )),
        },
    }
}

/// The target branch the repository lands on.
fn target_name(repo: &Path) -> Result<String, String> {
    let s = settings::for_repository(repo).unwrap_or_default();
    settings::target_for(repo, &s)
        .ok_or_else(|| format!("{} has no target branch to cut from", repo.display()))
}

/// The queue target: `origin/<target>` after a fetch, else the local `<target>`.
fn target_base(repo: &Path) -> Result<Base, String> {
    let target = target_name(repo)?;
    if let Ok(Some(sha)) = git::fetch_target(repo, &target) {
        return Ok(Base {
            sha,
            from: format!("origin/{target}"),
        });
    }
    if let Some(sha) = git::branch_head(repo, &target) {
        return Ok(Base { sha, from: target });
    }
    Err(format!(
        "the queue target `{target}` exists neither on origin nor as a local branch in {}",
        repo.display()
    ))
}

/// The HEAD of the checkout the caller named.
fn head_base(repo: &Path, source: &Path) -> Result<Base, String> {
    match tgit::head_of(source) {
        Ok(sha) => Ok(Base {
            sha,
            from: format!("HEAD of {}", source.display()),
        }),
        Err(why) => Err(format!(
            "a package cut from `head` is cut from the HEAD of the worktree it is named on, and \
             that HEAD cannot be read: {why}. Cutting it from {}'s HEAD instead would start it on \
             commits the caller did not name, so nothing was made",
            repo.display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_tools::lifecycle::{Places, make_worktree_from};
    use std::path::PathBuf;

    fn git(dir: &Path, args: &[&str]) -> String {
        // The shared fixture git: the box's config is held out, so a global `commit.gpgsign`
        // cannot decide whether the queue has a branch to gate.
        let out = letibot_testenv::git_in(dir)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commits(repo: &Path, message: &str) {
        std::fs::write(repo.join("work.txt"), message).unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", message]);
    }

    /// A repository whose one local branch is `main`, then a side branch checked out one commit
    /// ahead: the checkout's HEAD is `side`, the target is `main`.
    fn repo_on_a_side_branch(tag: &str) -> (PathBuf, String, String) {
        let root = std::env::temp_dir().join(format!(
            "letibot-package-base-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.email", "t@example.com"]);
        git(&root, &["config", "user.name", "T"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        commits(&root, "main");
        let main_sha = git(&root, &["rev-parse", "HEAD"]);
        git(&root, &["checkout", "-q", "-b", "side"]);
        commits(&root, "side");
        let side_sha = git(&root, &["rev-parse", "HEAD"]);
        assert_ne!(main_sha, side_sha);
        (root, main_sha, side_sha)
    }

    fn places(root: &Path) -> Places {
        let at = |n: &str| {
            let p = root.join(n);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        Places {
            gc_root: at("gc"),
            box_id: "lab2x1".into(),
            settings: Default::default(),
            data_dir: at("data"),
            rundir: at("run"),
            daemon_logs: at("logs"),
            firecode_runs: None,
            firecode_cache: None,
            proc_root: at("proc"),
            cgroup_fs: at("cg"),
            docker_engine: None,
        }
    }

    /// A package cut from a folder whose HEAD is on a side branch starts at the target, not at
    /// the side branch's HEAD.
    #[test]
    fn a_package_from_a_side_branch_checkout_is_cut_from_the_target() {
        let (repo, main_sha, side_sha) = repo_on_a_side_branch("target");
        let base = resolve(&repo, &repo, None).expect("the target resolves");
        assert_eq!(
            base.sha, main_sha,
            "the target is main, not the side branch"
        );
        assert_eq!(base.from, "main");
        let made = make_worktree_from(
            &places(&repo),
            "s-pkg-target",
            &repo,
            "pkg",
            &base.sha,
            &base.from,
        )
        .expect("the worktree");
        assert_eq!(
            git(&made.path, &["rev-parse", "HEAD"]),
            main_sha,
            "the package's tree starts at the target"
        );
        assert_ne!(side_sha, main_sha);
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// `base: head` is the opt-in that cuts from the folder's HEAD.
    #[test]
    fn base_head_cuts_from_the_checkouts_head() {
        let (repo, _main_sha, side_sha) = repo_on_a_side_branch("head");
        let base = resolve(&repo, &repo, Some("head")).expect("HEAD resolves");
        assert_eq!(base.sha, side_sha);
        let made = make_worktree_from(
            &places(&repo),
            "s-pkg-head",
            &repo,
            "pkg",
            &base.sha,
            &base.from,
        )
        .expect("the worktree");
        assert_eq!(
            git(&made.path, &["rev-parse", "HEAD"]),
            side_sha,
            "base: head follows the checkout"
        );
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// A ref the caller names is cut at that commit.
    #[test]
    fn a_named_ref_is_cut_at_that_commit() {
        let (repo, main_sha, _side_sha) = repo_on_a_side_branch("ref");
        let base = resolve(&repo, &repo, Some("main")).expect("main resolves");
        assert_eq!(base.sha, main_sha);
        assert_eq!(base.from, "main");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// The project's `[queue] target` is what the default cut means.
    #[test]
    fn the_projects_queue_target_is_the_default() {
        let (repo, main_sha, _side_sha) = repo_on_a_side_branch("config");
        git(&repo, &["branch", "devel", "main"]);
        std::fs::write(repo.join("leticode.toml"), "[queue]\ntarget = \"devel\"\n").unwrap();
        let base = resolve(&repo, &repo, None).expect("the target resolves");
        assert_eq!(base.sha, main_sha);
        assert_eq!(base.from, "devel");
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// With an `origin` remote the target is fetched and cut at `origin/<target>`, ahead of a
    /// stale local branch; without one (or when origin cannot be reached) the local branch is
    /// the fallback.
    #[test]
    fn the_target_comes_from_origin_after_a_fetch() {
        let root = std::env::temp_dir().join(format!(
            "letibot-package-origin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let remote = root.join("origin.git");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "--bare", "-b", "main"]);
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "t@example.com"]);
        git(&work, &["config", "user.name", "T"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        commits(&work, "local");
        git(
            &work,
            &["remote", "add", "origin", &remote.to_string_lossy()],
        );
        git(&work, &["push", "-q", "origin", "main"]);
        let local_head = git(&work, &["rev-parse", "main"]);

        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        git(
            &root,
            &[
                "clone",
                "-q",
                &remote.to_string_lossy(),
                &other.to_string_lossy(),
            ],
        );
        git(&other, &["config", "user.email", "t@example.com"]);
        git(&other, &["config", "user.name", "T"]);
        git(&other, &["config", "commit.gpgsign", "false"]);
        commits(&other, "origin moved");
        git(&other, &["push", "-q", "origin", "main"]);
        let theirs = git(&other, &["rev-parse", "HEAD"]);
        assert_ne!(local_head, theirs);

        let base = resolve(&work, &work, None).expect("the target resolves");
        assert_eq!(base.sha, theirs, "the cut is at origin/main's tip");
        assert_eq!(base.from, "origin/main");
        assert_eq!(
            git(&work, &["rev-parse", "main"]),
            local_head,
            "local main untouched"
        );

        // An origin that cannot be reached falls back to the local target.
        git(
            &work,
            &[
                "remote",
                "set-url",
                "origin",
                "/nonexistent/letibot-origin.git",
            ],
        );
        let base = resolve(&work, &work, None).expect("the local target resolves");
        assert_eq!(base.sha, local_head);
        assert_eq!(base.from, "main");
        let _ = std::fs::remove_dir_all(&root);
    }
}
