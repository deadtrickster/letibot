//! Work a VM's copy may hold that exists nowhere else: what is checked before the booted copy is
//! removed, and what is carried out of the guest before it goes down (`docs/lifecycle.md` d.8).

use std::path::{Path, PathBuf};
use std::process::Stdio;

use sha2::{Digest, Sha256};

/// The guest's commits and uncommitted work, saved on the host as a bundle before the VM stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rescue {
    pub bundle: PathBuf,
    /// The guest's HEAD.
    pub head: String,
    /// Commits past the base, when the base was known.
    pub commits: Option<u64>,
    pub dirty: bool,
}

impl Rescue {
    /// The ref inside the bundle: HEAD, or a commit of the dirty tree on top of it.
    pub const REF: &'static str = "refs/letibot/rescue";

    pub fn what(&self) -> String {
        let commits = match self.commits {
            Some(0) | None => None,
            Some(1) => Some("1 commit".to_string()),
            Some(n) => Some(format!("{n} commits")),
        };
        match (commits, self.dirty) {
            (Some(c), true) => format!("{c} and uncommitted changes"),
            (Some(c), false) => c,
            (None, true) => "uncommitted changes".into(),
            (None, false) => format!("HEAD {}", short(&self.head)),
        }
    }

    pub fn fetch_line(&self) -> String {
        format!(
            "`git fetch {} {}:refs/heads/rescued`",
            self.bundle.display(),
            Self::REF
        )
    }
}

/// A sha short enough to read in a sentence and long enough to type back.
pub fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

fn git(dir: &Path) -> std::process::Command {
    let mut c = std::process::Command::new("git");
    c.arg("-C")
        .arg(dir)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    c
}

fn out(mut c: std::process::Command) -> Option<Vec<u8>> {
    let o = c.output().ok()?;
    o.status.success().then_some(o.stdout)
}

/// `git` in `dir` with its stderr KEPT. The keep checks above ask a yes-or-a-no question and null
/// it; the copy-out door refuses with git's own sentence, so this is the one spelling that
/// carries the reason out instead of dropping it.
pub(crate) fn git_said(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut c = std::process::Command::new("git");
    c.arg("-C").arg(dir).args(args).stdin(Stdio::null());
    let o = c
        .output()
        .map_err(|e| format!("git {} could not be run here: {e}", args.join(" ")))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string());
    }
    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
    Err(if err.is_empty() {
        format!(
            "git {} exited {}",
            args.join(" "),
            o.status.code().unwrap_or(-1)
        )
    } else {
        err
    })
}

/// Whether `git` in `dir` exits 0: a question about the repository, not a step that changes it.
pub(crate) fn git_yes(dir: &Path, args: &[&str]) -> bool {
    git_said(dir, args).is_ok()
}

/// HEAD of the repository at `dir`, when it is one with a commit.
pub fn git_head(dir: &Path) -> Option<String> {
    let mut c = git(dir);
    c.args(["rev-parse", "-q", "--verify", "HEAD"]);
    let s = String::from_utf8(out(c)?).ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// Why `copy` must not be removed, or `None` when everything in it is also in `source`: a HEAD
/// no ref of the source contains, or a change whose content the source does not have. A path
/// the copy left out by `exclude` is not a change.
pub fn holds_work(copy: &Path, source: &Path, exclude: &[String]) -> Option<String> {
    let head = git_head(copy)?;
    if git_head(source).is_some() {
        let mut c = git(source);
        c.args([
            "for-each-ref",
            "--count=1",
            "--format=x",
            "--contains",
            &head,
        ]);
        let reachable = out(c).is_some_and(|o| !o.is_empty());
        if !reachable {
            return Some(format!(
                "its HEAD {} is in no ref of {}",
                short(&head),
                source.display()
            ));
        }
    }
    let mut c = git(copy);
    c.args(["status", "--porcelain=v1", "-z", "--untracked-files=all"]);
    let Some(status) = out(c) else {
        return Some("`git status` could not be read in it".into());
    };
    let mut changed = Vec::new();
    let mut records = status.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(rec) = records.next() {
        if rec.len() < 4 {
            continue;
        }
        let path = String::from_utf8_lossy(&rec[3..]).into_owned();
        if matches!(rec[0], b'R' | b'C') {
            records.next();
        }
        if !same_in_both(copy, source, &path, exclude) {
            changed.push(path);
        }
    }
    match changed.len() {
        0 => None,
        n => Some(format!(
            "{n} changed path(s) the source does not have, first `{}`",
            changed[0]
        )),
    }
}

fn same_in_both(copy: &Path, source: &Path, path: &str, exclude: &[String]) -> bool {
    let (c, s) = (copy.join(path), source.join(path));
    match (std::fs::symlink_metadata(&c), std::fs::symlink_metadata(&s)) {
        (Err(_), Err(_)) => true,
        (Err(_), Ok(_)) => excluded(path, exclude),
        (Ok(cm), Ok(sm)) if cm.file_type().is_symlink() && sm.file_type().is_symlink() => {
            std::fs::read_link(&c).ok() == std::fs::read_link(&s).ok()
        }
        (Ok(cm), Ok(sm)) if cm.is_file() && sm.is_file() => {
            cm.len() == sm.len() && std::fs::read(&c).ok() == std::fs::read(&s).ok()
        }
        _ => false,
    }
}

fn excluded(path: &str, exclude: &[String]) -> bool {
    let p = format!("/{path}/");
    exclude.iter().any(|e| p.contains(&format!("/{e}/")))
}

/// The guest command that stages the work, and `pkg/` is left out of it: untracked `pkg/` is the
/// package brief the host wrote into the copy, not the guest's work, so a tree with nothing else
/// changed is clean.
pub(crate) fn guest_stage_into(project: &str, base: Option<&str>, bundle: &str) -> String {
    let base = base.unwrap_or("");
    format!(
        "cd {project} 2>/dev/null || exit 0\n\
         head=$(git rev-parse -q --verify HEAD 2>/dev/null) || exit 0\n\
         base='{base}'\n\
         dirty=0; [ -n \"$(git status --porcelain --untracked-files=normal -- . ':(exclude)pkg' 2>/dev/null | head -c1)\" ] && dirty=1\n\
         if [ \"$dirty\" = 0 ] && {{ [ -z \"$base\" ] || [ \"$head\" = \"$base\" ]; }}; then echo CLEAN; exit 0; fi\n\
         tip=$head\n\
         if [ \"$dirty\" = 1 ]; then\n\
           idx=$(mktemp); rm -f \"$idx\"\n\
           GIT_INDEX_FILE=$idx git read-tree HEAD || exit 3\n\
           GIT_INDEX_FILE=$idx git add -A -- . ':(exclude)pkg' || exit 3\n\
           tree=$(GIT_INDEX_FILE=$idx git write-tree) || exit 3\n\
           rm -f \"$idx\"\n\
           tip=$(git -c user.name=letibot -c user.email=letibot@localhost commit-tree -p HEAD \
                 -m 'letibot: uncommitted work when the VM went down' \"$tree\") || exit 3\n\
         fi\n\
         git update-ref {r} \"$tip\" || exit 4\n\
         n=-\n\
         if [ -n \"$base\" ] && git cat-file -e \"$base^{{commit}}\" 2>/dev/null; then\n\
           n=$(git rev-list --count \"$base..$head\")\n\
           [ \"$tip\" = \"$base\" ] || git bundle create {b} {r} \"^$base\" >/dev/null 2>&1 || exit 5\n\
         else\n\
           git bundle create {b} {r} >/dev/null 2>&1 || exit 5\n\
         fi\n\
         echo \"WORK $head $n $dirty\"",
        r = Rescue::REF,
        b = bundle,
    )
}

/// Where a copy's guest stages the bundle before it is read out: ONE name per copy, because
/// `git bundle create` writes `<path>.lock` and two guests sharing a `/tmp` would take each
/// other's work. The name is a digest, so a copy's path is what identifies the bundle.
pub fn guest_bundle(project: &Path) -> String {
    let digest = Sha256::digest(project.as_os_str().as_encoded_bytes());
    let tag: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("/tmp/letibot-rescue-{tag}.bundle")
}

/// Whether `bundle` names `head` as its ref: what was read out is the work that was staged.
pub fn bundle_names(bundle: &Path, head: &str) -> bool {
    let mut c = std::process::Command::new("git");
    c.arg("bundle").arg("list-heads").arg(bundle);
    c.stdin(Stdio::null()).stderr(Stdio::null());
    out(c).is_some_and(|o| String::from_utf8_lossy(&o).contains(head))
}

/// A bundle larger than this is not read out over `firecode in`; the refusal is said instead.
pub const MAX_BUNDLE: u64 = 512 * 1024 * 1024;

/// `WORK <head> <commits|-> <dirty>`, parsed.
pub fn parse_stage(line: &str) -> Option<(String, Option<u64>, bool)> {
    let mut w = line.split_whitespace();
    if w.next()? != "WORK" {
        return None;
    }
    let head = w.next()?.to_string();
    let commits = w.next()?.parse().ok();
    let dirty = w.next()? == "1";
    Some((head, commits, dirty))
}

// ---------------------------------------------------------------------------
// The door that carries a branch out WHILE the VM is still running (`sync_out`).
// ---------------------------------------------------------------------------

/// The ref the door fetches the guest's branch into before it decides: a name of the harness's
/// own, so a host branch is never moved until the fast-forward is proven.
pub const SYNC_REF: &str = "refs/letibot/sync-out";

/// What the guest's branch came to on the host. The VM stop's copy-out narrowed to one branch
/// and one direction: the dirty tree is NOT in it, because a fast-forward carries commits and
/// uncommitted work is firecode's own copy-out to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    /// The branch carried, the same name on both sides.
    pub branch: String,
    /// The host worktree the branch was fast-forwarded in: said in the answer because the session
    /// cannot read that path, and needs to know which tree a check must be run against.
    pub worktree: PathBuf,
    /// The host's tip when the door was called.
    pub from: String,
    /// The host's tip now — `from` when the host already held every commit the guest has.
    pub to: String,
    /// The commits the host took: 0 when it had them already.
    pub commits: u64,
    /// The guest's tree holds changes that are not committed, which were NOT carried.
    pub dirty: bool,
}

/// What the guest said about its own branch: the name, the tip, whether the tree is dirty, and
/// the size of the bundle staged for the host. `bundle` is `None` when the branch had nothing
/// past the base to stage, which is the one case with no bytes to read out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestBranch {
    pub branch: String,
    pub head: String,
    pub dirty: bool,
    pub bundle: Option<u64>,
}

/// Where a copy's guest stages the branch bundle: ONE name per copy, for the reason
/// [`guest_bundle`] gives, and a name of its own so a door call and the `down` rescue of the
/// same copy cannot take each other's bundle lock.
pub fn guest_sync_bundle(project: &Path) -> String {
    let digest = Sha256::digest(project.as_os_str().as_encoded_bytes());
    let tag: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("/tmp/letibot-sync-{tag}.bundle")
}

/// The guest command that stages its branch as a bundle the host reads out — the same carriage
/// as [`guest_stage_into`], with the branch taken as it is rather than the dirty tree swept in
/// on top of it. The refusals are said as words because the door repeats them: `NO TREE` (the
/// copy is not there), `NO COMMIT` (nothing to carry yet), `DETACHED` (HEAD is not on a branch,
/// so there is no branch to fast-forward) and `NO BUNDLE` (git refused to write it).
pub(crate) fn guest_branch_bundle(project: &str, base: Option<&str>, bundle: &str) -> String {
    let base = base.unwrap_or("");
    format!(
        "cd {project} 2>/dev/null || {{ echo 'NO TREE'; exit 1; }}\n\
         base='{base}'\n\
         head=$(git rev-parse -q --verify HEAD 2>/dev/null) || {{ echo 'NO COMMIT'; exit 1; }}\n\
         branch=$(git symbolic-ref -q --short HEAD 2>/dev/null) || {{ echo DETACHED; exit 1; }}\n\
         dirty=0; [ -n \"$(git status --porcelain --untracked-files=normal -- . ':(exclude)pkg' 2>/dev/null | head -c1)\" ] && dirty=1\n\
         size=-\n\
         if [ -z \"$base\" ] || [ \"$head\" != \"$base\" ]; then\n\
           git bundle create {b} \"$branch\" ${{base:+^$base}} >/dev/null 2>&1 || {{ echo 'NO BUNDLE'; exit 2; }}\n\
           size=$(wc -c < {b} | tr -d ' ')\n\
         fi\n\
         echo \"SYNC $branch $head $dirty $size\"",
        b = bundle,
    )
}

/// `SYNC <branch> <head> <dirty> <bytes|->`, parsed. The branch is everything up to the LAST
/// three fields rather than the next word, because a git ref name may hold a space while a sha,
/// a `0`/`1` and a byte count never do.
pub fn parse_branch(line: &str) -> Option<GuestBranch> {
    let rest = line.trim().strip_prefix("SYNC ")?;
    let mut w: Vec<&str> = rest.split_whitespace().collect();
    if w.len() < 4 {
        return None;
    }
    let size = w.pop()?;
    let dirty = w.pop()? == "1";
    let head = w.pop()?.to_string();
    if head.len() != 40 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(GuestBranch {
        branch: w.join(" "),
        head,
        dirty,
        bundle: if size == "-" { None } else { size.parse().ok() },
    })
}

/// The one ref a bundle carries, as `<sha> <ref>`. The door reads the incoming commit and its
/// ref name out of the bundle rather than from what the guest echoed, so what is fetched is what
/// was written.
pub fn bundle_head(bundle: &Path) -> Option<(String, String)> {
    let mut c = std::process::Command::new("git");
    c.arg("bundle").arg("list-heads").arg(bundle);
    c.stdin(Stdio::null()).stderr(Stdio::null());
    let o = c.output().ok()?;
    if !o.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&o.stdout)
        .lines()
        .next()?
        .to_string();
    let mut w = line.split_whitespace();
    let sha = w.next()?.to_string();
    let r = w.next()?.to_string();
    (!sha.is_empty() && !r.is_empty()).then_some((sha, r))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture command with the box's git config held out of it and an identity of its own: a
    /// global `commit.gpgsign` needs a key no seat has. The one spelling is `letibot-testenv`'s.
    fn run(dir: &Path, prog: &str, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new(prog);
        cmd.current_dir(dir);
        letibot_testenv::git_off_box(&mut cmd);
        let out = cmd.args(args).output().expect(prog);
        assert!(
            out.status.success(),
            "{prog} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The package brief alone is no work to rescue, and beside real work it stays out of the wip.
    #[test]
    fn the_rescue_wip_leaves_the_package_brief_out() {
        let root = std::env::temp_dir().join(format!("letibot-keep-pkg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tree = root.join("tree");
        std::fs::create_dir_all(tree.join("pkg")).unwrap();
        run(&tree, "git", &["init", "-q", "-b", "main"]);
        std::fs::write(tree.join("a.txt"), "one\n").unwrap();
        run(&tree, "git", &["add", "-A"]);
        run(&tree, "git", &["commit", "-q", "-m", "one"]);
        let base = run(&tree, "git", &["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(tree.join("pkg/BRIEF.md"), "the brief\n").unwrap();
        let bundle = root.join("rescue.bundle");
        let script = guest_stage_into(
            tree.to_str().unwrap(),
            Some(&base),
            bundle.to_str().unwrap(),
        );
        assert_eq!(run(&root, "sh", &["-c", &script]).trim(), "CLEAN");

        std::fs::write(tree.join("a.txt"), "one\ntwo\n").unwrap();
        let said = run(&root, "sh", &["-c", &script]);
        assert!(said.starts_with("WORK "), "{said}");
        let back = root.join("back");
        std::fs::create_dir_all(&back).unwrap();
        run(&back, "git", &["init", "-q"]);
        run(
            &back,
            "git",
            &[
                "fetch",
                "-q",
                tree.to_str().unwrap(),
                &format!("{}:refs/heads/r", Rescue::REF),
            ],
        );
        let files = run(&back, "git", &["ls-tree", "-r", "--name-only", "r"]);
        assert!(files.contains("a.txt"), "{files}");
        assert!(!files.contains("pkg/"), "the brief was swept in: {files}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The branch bundle the copy-out door stages: the branch as it is, the dirty tree said but
    /// not carried, the brief left out of the dirty check, and a detached HEAD refused by name -
    /// there is no branch to fast-forward, and guessing one would move the wrong ref.
    #[test]
    fn the_branch_bundle_carries_the_branch_and_says_the_dirty_tree() {
        let root = std::env::temp_dir().join(format!("letibot-keep-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tree = root.join("tree");
        std::fs::create_dir_all(tree.join("pkg")).unwrap();
        run(&tree, "git", &["init", "-q", "-b", "pk/topic"]);
        std::fs::write(tree.join("a.txt"), "one\n").unwrap();
        run(&tree, "git", &["add", "-A"]);
        run(&tree, "git", &["commit", "-q", "-m", "one"]);
        let base = run(&tree, "git", &["rev-parse", "HEAD"]).trim().to_string();
        let bundle = root.join("branch.bundle");
        let script = guest_branch_bundle(
            tree.to_str().unwrap(),
            Some(&base),
            bundle.to_str().unwrap(),
        );

        // The branch is still at the base: nothing to stage, and the line says so with `-`.
        let said = run(&root, "sh", &["-c", &script]);
        let at_base = parse_branch(said.trim()).unwrap_or_else(|| panic!("{said}"));
        assert_eq!(at_base.branch, "pk/topic", "{said}");
        assert_eq!(at_base.head, base);
        assert!(!at_base.dirty, "{said}");
        assert_eq!(at_base.bundle, None, "{said}");
        assert!(!bundle.exists(), "a branch at its base staged a bundle");

        // The host's side of the carriage, taken where the host actually stands: a repository
        // that holds the base and nothing past it. The bundle is THIN - it carries the commits
        // after the base and names the base as its prerequisite - so a repository without the
        // base cannot take it, which is the same reason the door can only ever fast-forward a
        // tree that still holds the commit the copy was made at.
        let back = root.join("back");
        std::fs::create_dir_all(&back).unwrap();
        run(&back, "git", &["init", "-q", "-b", "other"]);
        run(
            &back,
            "git",
            &[
                "fetch",
                "-q",
                tree.to_str().unwrap(),
                "refs/heads/pk/topic:refs/heads/base",
            ],
        );
        assert_eq!(run(&back, "git", &["rev-parse", "base"]).trim(), base);

        // Work, an uncommitted change and the host's brief: the commit is carried, the dirty
        // tree and the brief are not, and the line says the tree is dirty.
        std::fs::write(tree.join("a.txt"), "one\ntwo\n").unwrap();
        run(&tree, "git", &["add", "-A"]);
        run(
            &tree,
            "git",
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "two",
            ],
        );
        std::fs::write(tree.join("scratch.txt"), "uncommitted\n").unwrap();
        std::fs::write(tree.join("pkg/BRIEF.md"), "the brief\n").unwrap();
        let head = run(&tree, "git", &["rev-parse", "HEAD"]).trim().to_string();
        let said = run(&root, "sh", &["-c", &script]);
        let staged = parse_branch(said.trim()).unwrap_or_else(|| panic!("{said}"));
        assert_eq!(staged.branch, "pk/topic", "{said}");
        assert_eq!(staged.head, head);
        assert!(staged.dirty, "the uncommitted file was not said: {said}");
        let bytes = staged
            .bundle
            .expect("the branch past its base staged no bundle");
        assert!(bytes > 0, "{said}");

        // And the bundle is the branch: the base-holding repository takes it as `taken`, with the
        // commit in it and neither the dirty file nor the brief.
        run(
            &back,
            "git",
            &[
                "fetch",
                "-q",
                bundle.to_str().unwrap(),
                "refs/heads/pk/topic:refs/heads/taken",
            ],
        );
        assert_eq!(
            run(&back, "git", &["rev-parse", "taken"]).trim(),
            head,
            "the bundle is not the branch tip"
        );
        let files = run(&back, "git", &["ls-tree", "-r", "--name-only", "taken"]);
        assert!(files.contains("a.txt"), "{files}");
        assert!(
            !files.contains("scratch.txt"),
            "the dirty tree rode along: {files}"
        );
        assert!(!files.contains("pkg/"), "the brief rode along: {files}");
        let (sha, name) = bundle_head(&bundle).expect("the bundle names its ref");
        assert_eq!(
            (sha.as_str(), name.as_str()),
            (head.as_str(), "refs/heads/pk/topic")
        );

        // A detached HEAD has no branch to carry, and that is said rather than guessed.
        run(&tree, "git", &["checkout", "-q", "--detach"]);
        let o = std::process::Command::new("sh")
            .arg("-c")
            .arg(&script)
            .current_dir(&root)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&o.stdout).trim(),
            "DETACHED",
            "a detached HEAD was not refused by name"
        );
        assert!(!o.status.success(), "a detached HEAD exited 0");
        let _ = std::fs::remove_dir_all(&root);
    }
}
