//! The queues, end to end: the child that finishes, the review row it leaves, and the landing. A `task_start` child
//! is recorded, finishes, and its branch goes up for review naming the repository, the target and the head, and the
//! worker claims, judges and lands it. Not a live test: the vocabulary is the only apparatus, the store a temp file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use letibot_sessionlog::registry::{Registry as SessionRegistry, SessionWiring};
use letibot_tokencore::store::{
    Approval, LeaseClaim, MergePriority, MergeState, Move, NewReview, ReviewKind, ReviewState,
};
use letibot_tools::builtins::task::{Finished, TaskRunner as _, WorktreePlacement};

use super::*;
use crate::mergequeue::gate::GreenGate;
use crate::mergequeue::serve::{Pass, QueueDoor, QueueEnv, RepoQueue};
use crate::sessions::Sessions;

/// The branch every child in this file is on: `worktree_branch`'s own shape, `agent/<slug>`, so a
/// name that reaches the queue here is a name `task_start` produces.
const SLUG: &str = "queue-e2e-child";

// ===== The fixture: the vocabulary, a temp store, and two hubs =====

/// A directory that removes itself, because a test that leaks a repo and a store per run
/// eventually fills the disk and the run that finds out is not this one.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = letibot_testenv::temp_dir().join(format!(
            "{tag}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock before epoch")
                .as_nanos(),
            {
                static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            }
        ));
        std::fs::create_dir_all(&path).expect("creating the temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Everything the tests here start from, built once. The store is a temp file, because a test that opened the
/// operator's would write rows into a live queue. Two sessions are registered because `enqueue_finished` publishes to
/// one hub and broadcasts to every hub, and that difference is half of what this file asserts.
struct Fixture {
    /// Held, not read: dropping it deletes the repo and the store.
    dir: TempDir,
    db: PathBuf,
    parts: Parts,
    cfg: Config,
    registry: Arc<SessionRegistry>,
    /// The session whose child finished - where the `merge_queued` sentence goes.
    parent: Arc<Hub>,
    /// A session attached somewhere else - where only the broadcast goes, and the case the
    /// queue pane exists for.
    elsewhere: Arc<Hub>,
}

impl Fixture {
    /// `None` after announcing the skip, when this box has no vocabulary GGUF - the shape
    /// `compact.rs` uses, and the only apparatus any test here needs.
    fn new(tag: &str) -> Option<Self> {
        let gguf = crate::vocab_gguf()?;
        let dir = TempDir::new(&format!("letibot-queue-e2e-{tag}"));
        // The project's session is the `[queue] owner` this fixture's queue news reaches.
        std::fs::write(
            dir.path().join("leticode.toml"),
            "[queue]\nowner = \"s-parent\"\n",
        )
        .expect("the project file");
        let db = dir.path().join("sessions.db");
        let mut cfg = Config::for_this_box(dir.path());
        cfg.vocab_gguf = Some(gguf);
        // The `--store`, which is the whole of what makes a daemon able to enqueue at all.
        cfg.store = Some(db.clone());
        cfg.session_id = "s-parent".into();
        // Nothing here reaches an endpoint, and the one path that could would spend the whole
        // retry ladder learning that.
        cfg.http_retries = 0;
        let parts = Parts::load(&cfg).expect("the vocabulary must load");
        let registry = SessionRegistry::new();
        let parent = registry
            .create("s-parent", "", SessionWiring::default())
            .expect("the parent registers");
        let elsewhere = registry
            .create("s-elsewhere", "", SessionWiring::default())
            .expect("a session attached elsewhere registers");
        Some(Self {
            dir,
            db,
            parts,
            cfg,
            registry,
            parent,
            elsewhere,
        })
    }

    /// [`Fixture::new`] seated in a checkout: `[queue] owner` is read per repository of the
    /// workspace, so a session seated in none is told nothing of the queue.
    fn in_a_checkout(tag: &str) -> Option<Self> {
        let fx = Self::new(tag)?;
        git(fx.dir.path(), &["init", "-q", "-b", "main"]);
        Some(fx)
    }

    /// The runner, with the children `start_worktree` would have recorded. `for_enqueue` is the
    /// test-only constructor beside the type: the four facts the enqueue reads, and `None` for the
    /// eleven a spawn reads.
    fn runner(&self, placed: Vec<PlacedChild>) -> HarnessTaskRunner {
        HarnessTaskRunner::for_enqueue(&self.parts, self.cfg.clone(), self.registry.clone(), placed)
    }

    /// The store, opened fresh - a connection that did not write the row.
    fn store(&self) -> Store {
        Store::open(&self.db).expect("the store reopens")
    }
}

/// A repo with `main` and one worktree per child, the shape `task_start` arranges: each branch cut from `main`'s single
/// commit, checked out under `worktrees/<slug>`, with one commit of its own. `children` is `(slug, text)`, and two
/// children writing different text to one line is the conflict fixture.
fn repo_with_children(under: &Path, children: &[(&str, &str)]) -> (PathBuf, String, Vec<Branch>) {
    let root = under.join("repo");
    std::fs::create_dir_all(&root).expect("the repo's directory");
    git(&root, &["init", "-q", "-b", "main"]);
    letibot_tools::testing::repo_config(&root);
    std::fs::write(root.join("a.txt"), "one\ntwo\nthree\n").expect("write");
    std::fs::write(
        root.join("AGENTS.md"),
        "## Merge gate\n\n```sh\ntrue\n```\n",
    )
    .expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "main's own work"]);
    let base_sha = sha(&root, "main");

    let mut branches = Vec::new();
    for (slug, body) in children {
        let worktree = root.join("worktrees").join(slug);
        let branch = format!("agent/{slug}");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                worktree.to_str().expect("a utf-8 temp path"),
                "-b",
                &branch,
                "main",
            ],
        );
        std::fs::write(worktree.join("a.txt"), body).expect("write");
        git(&worktree, &["add", "-A"]);
        git(&worktree, &["commit", "-qm", "the child's work"]);
        let at = sha(&worktree, &branch);
        branches.push(Branch {
            worktree,
            branch,
            sha: at,
        });
    }
    (root, base_sha, branches)
}

/// One child's branch, as `task_start` left it.
struct Branch {
    worktree: PathBuf,
    branch: String,
    /// The commit the branch is at - what `main` must be after the queue lands it.
    sha: String,
}

impl Branch {
    /// The placement the runner records for this child: the three facts `start_worktree` reads out
    /// of git and keeps, and the one it decides.
    fn placement(&self, base_sha: &str) -> WorktreePlacement {
        WorktreePlacement {
            path: self.worktree.display().to_string(),
            branch: self.branch.clone(),
            base_sha: base_sha.to_string(),
            main_tree: false,
        }
    }
}

/// Run one git command in `dir`, asserting it succeeds, so a failure names the command and git's
/// own words rather than panicking on a bare `expect`.
fn git(dir: &Path, args: &[&str]) {
    let out = letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Whether a git command in `dir` succeeds, for the assertions that are about a command failing,
/// which is how a deleted branch is observed.
fn git_ok(dir: &Path, args: &[&str]) -> bool {
    letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// The SHA of `rev` in `dir`.
fn sha(dir: &Path, rev: &str) -> String {
    let out = letibot_tools::testing::git(dir)
        .args(["rev-parse", rev])
        .output()
        .expect("git");
    assert!(out.status.success(), "git rev-parse {rev}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A door that drops: what the queue says is asserted where it is said.
struct Quiet;

impl QueueDoor for Quiet {
    fn announce(&self, _event: SessionEvent) {}
    fn ring_reviewers(&self) {}
    fn ring_project(&self, _session_id: &str) -> Result<String, String> {
        Ok(String::new())
    }
}

/// The repository's queue worker, holding its lease, with a green gate. The gate itself is asserted
/// in `mergequeue::serve::tests` against real steps.
fn worker(fx: &Fixture, repo: &Path) -> RepoQueue {
    let me = LeaseClaim {
        owner: "e2e/1/1".into(),
        pid: 1,
        host: "e2e".into(),
        build: "e2e".into(),
    };
    let store = fx.store();
    let repo = std::fs::canonicalize(repo).expect("the repo canonicalizes");
    store
        .acquire_queue_lease(&repo.display().to_string(), &me, 1, u64::MAX / 2)
        .expect("the lease");
    RepoQueue::new(
        store,
        repo,
        Arc::new(QueueEnv {
            me,
            gate: Arc::new(GreenGate),
            door: Arc::new(Quiet),
            // No reviewer is started here, so no verdict can be waiting at a desk.
            desk: None,
            settings: Arc::new(|_| Ok(Default::default())),
            landing_root: crate::mergequeue::serve::tests::test_landing_root(),
            gate_deadline: std::time::Duration::from_secs(60),
            gate_setup_deadline: crate::mergequeue::gate::GATE_SETUP_DEADLINE,
            gate_lock: None,
            review_deadline_ms: crate::mergequeue::serve::REVIEW_DEADLINE_MS,
            reviewer_start_grace_ms: crate::mergequeue::serve::REVIEWER_START_GRACE_MS,
            idle: std::time::Duration::from_millis(10),
            reviewers_at_once: None,
            hosts: crate::mergequeue::review::hosts::ReviewHosts::new(),
            reviewer_hosts: Some(vec!["local".to_string()]),
            claude: None,
        }),
    )
}

/// The reviewer's accept, written the way the review pool writes it: bound to the head the queue's
/// claim read.
fn accept(fx: &Fixture, id: &str) -> String {
    let s = fx.store();
    let r = s.review_row(id).expect("reads").expect("the row");
    assert_eq!(r.state, ReviewState::Reviewing, "claimed first: {r:?}");
    let merge_id = format!("m-{id}");
    assert!(
        s.approve_review(
            id,
            &Approval {
                expect: ReviewState::Reviewing,
                expect_owner: Some(r.owner.clone()),
                reviewed_sha: r.head_sha.clone(),
                reviewed_base: String::new(),
                by: "reviewer:sub-r".into(),
                reasons: vec!["the artifact does what the brief asked".into()],
                files: vec!["a.txt".into()],
                commands: vec![],
                why: "accepted".into(),
                merge_id: merge_id.clone(),
            },
            3,
        )
        .expect("the verdict")
    );
    merge_id
}

fn passes(q: &RepoQueue, n: usize) {
    let stop = std::sync::atomic::AtomicBool::new(false);
    for _ in 0..n {
        assert_ne!(q.settle(&stop).expect("a pass"), Pass::LostLease);
    }
}

/// Whether this hub's log carries a queue move about `id`: read off a real hub, because the door
/// under test is `Registry::broadcast`.
fn heard_about(hub: &Hub, id: &str) -> bool {
    hub.retained()
        .iter()
        .any(|env| matches!(&env.event, SessionEvent::QueueMoved { id: i, .. } if i == id))
}

/// The sentence a hub was given under `code`, if it was given one.
fn warning(hub: &Hub, code: &str) -> Option<String> {
    hub.retained().iter().find_map(|env| match &env.event {
        SessionEvent::Warning {
            code: c, detail, ..
        } if c == code => Some(detail.clone()),
        _ => None,
    })
}

// ===== The tests =====

/// A finished child leaves a review row, and the queues review and land it.
#[test]
fn a_finished_child_leaves_a_review_row_and_the_queues_land_it() {
    let Some(fx) = Fixture::new("lands") else {
        return;
    };
    let (root, base_sha, branches) =
        repo_with_children(fx.dir.path(), &[(SLUG, "ONE\ntwo\nthree\n")]);
    let child = &branches[0];
    let handle = "s-parent-sub-1";
    let brief = "make the queue pane show the brief the child was given";
    let placed = PlacedChild::of(handle, brief, &child.placement(&base_sha))
        .expect("a worktree child is recorded");
    let runner = fx.runner(vec![placed]);

    runner.enqueue_finished(handle);

    let row = fx
        .store()
        .review_row(handle)
        .expect("reads")
        .expect("the enqueue wrote a review row for a child that finished");
    let repo_key = std::fs::canonicalize(&root).unwrap().display().to_string();
    assert_eq!(row.repository, repo_key, "the worktree's own repository");
    assert_eq!(
        row.target, "main",
        "the project's target (decision 12; `main` by default)"
    );
    assert_eq!(row.branch, child.branch);
    assert_eq!(row.base_sha, base_sha);
    assert_eq!(row.head_sha, child.sha, "the head as it is now");
    assert_eq!(
        row.brief, brief,
        "the ask, verbatim — the reviewer's only framing"
    );
    assert_eq!(row.session_id, handle, "the CHILD that finished the branch");
    assert_eq!(row.kind, ReviewKind::Branch);
    assert_eq!(row.priority, MergePriority::Subagent);
    assert_eq!(row.state, ReviewState::Waiting);
    assert!(
        fx.store().merge_rows(None).unwrap().is_empty(),
        "nothing is in the MERGE queue before a review approves it — two queues"
    );

    assert!(heard_about(&fx.parent, handle));
    assert!(
        heard_about(&fx.elsewhere, handle),
        "the move is broadcast: a pane may be open on any session"
    );
    let said = warning(&fx.parent, "merge_queued").expect("the parent is told");
    assert!(said.contains(&child.branch), "{said}");
    assert!(warning(&fx.elsewhere, "merge_queued").is_none());

    // The queues act on it: claimed, approved at the claimed head, landed.
    let q = worker(&fx, &root);
    passes(&q, 1);
    let m = accept(&fx, handle);
    passes(&q, 2);
    let landed = fx
        .store()
        .merge_row(&m)
        .expect("reads")
        .expect("the merge row");
    assert_eq!(landed.state, MergeState::Landed, "{landed:?}");
    assert_eq!(
        sha(&root, "main"),
        child.sha,
        "main had not moved, so the rebase is a no-op and main IS the child's commit"
    );
    assert!(
        !child.worktree.exists(),
        "the landed branch's worktree is retired"
    );
    assert!(!git_ok(
        &root,
        &["rev-parse", "--verify", "--quiet", &child.branch]
    ));
}

/// The second child's rebase conflicts, and the merge queue parks it with git's own words. Two
/// children cut from one commit writing the same line differently: the first lands, the second is
/// rebased onto what the first landed, and that conflicts.
#[test]
fn the_second_childs_rebase_conflicts_and_the_queue_parks_it() {
    let Some(fx) = Fixture::new("conflict") else {
        return;
    };
    let (root, base_sha, branches) = repo_with_children(
        fx.dir.path(),
        &[
            ("first", "FIRST\ntwo\nthree\n"),
            ("second", "SECOND\ntwo\nthree\n"),
        ],
    );
    let placed: Vec<PlacedChild> = branches
        .iter()
        .enumerate()
        .map(|(i, b)| {
            PlacedChild::of(
                &format!("s-parent-sub-{i}"),
                "the ask",
                &b.placement(&base_sha),
            )
            .expect("recorded")
        })
        .collect();
    let runner = fx.runner(placed);
    runner.enqueue_finished("s-parent-sub-0");
    runner.enqueue_finished("s-parent-sub-1");
    let q = worker(&fx, &root);
    passes(&q, 1);
    let m0 = accept(&fx, "s-parent-sub-0");
    let m1 = accept(&fx, "s-parent-sub-1");
    passes(&q, 3);
    assert_eq!(
        fx.store().merge_row(&m0).unwrap().unwrap().state,
        MergeState::Landed
    );
    let second = fx.store().merge_row(&m1).unwrap().unwrap();
    assert_eq!(second.state, MergeState::Conflict, "{second:?}");
    assert!(
        second.evidence.contains("does not rebase"),
        "{}",
        second.evidence
    );
    assert!(
        branches[1].worktree.exists(),
        "a conflict keeps the branch's own worktree — the evidence stays"
    );
}

/// A child of the main tree leaves no row: the rule `start_worktree` records by, and the enqueue's
/// own guard.
#[test]
fn a_child_of_the_main_tree_leaves_no_entry() {
    let Some(fx) = Fixture::new("main-tree") else {
        return;
    };
    let (root, base_sha, _branches) = repo_with_children(fx.dir.path(), &[]);
    let main_tree = WorktreePlacement {
        path: root.display().to_string(),
        branch: "main".into(),
        base_sha: base_sha.clone(),
        main_tree: true,
    };
    assert!(PlacedChild::of("s-parent-sub-1", "work in the main tree", &main_tree).is_none());
    let runner = fx.runner(vec![PlacedChild {
        handle: "s-parent-sub-1".into(),
        brief: "work in the main tree".into(),
        placement: main_tree,
    }]);
    let said = runner
        .finished("s-parent-sub-1")
        .expect("a child of the main tree is not an error");
    let Finished::NoBranch { why } = said else {
        panic!("a main-checkout child answered with a branch to land: {said:?}");
    };
    assert!(why.contains("main checkout"), "{why}");
    runner.enqueue_finished("s-parent-sub-1");
    assert!(fx.store().review_rows(None).expect("reads").is_empty());
    assert!(!heard_about(&fx.parent, "s-parent-sub-1"));
    assert!(warning(&fx.parent, "merge_not_queued").is_none());
}

/// A tree with nothing in it is nobody's deliverable: a failed child's worktree is retired when its branch adds nothing over base and the tree is clean.
/// A child that committed keeps its tree, the commit being the only copy.
#[test]
fn a_failed_childs_empty_tree_is_retired_and_one_with_work_is_kept() {
    let Some(fx) = Fixture::new("reap-empty") else {
        return;
    };
    let (root, base_sha, branches) =
        repo_with_children(fx.dir.path(), &[(SLUG, "ONE\ntwo\nthree\n")]);
    // A child that failed before it committed anything: its branch is at its base.
    let empty = root.join("worktrees").join("never-committed");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            empty.to_str().expect("a utf-8 temp path"),
            "-b",
            "agent/never-committed",
            "main",
        ],
    );
    let placed: Vec<PlacedChild> = [
        PlacedChild::of(
            "s-parent-sub-1",
            "work that never landed",
            &WorktreePlacement {
                path: empty.display().to_string(),
                branch: "agent/never-committed".into(),
                base_sha: base_sha.clone(),
                main_tree: false,
            },
        ),
        PlacedChild::of(
            "s-parent-sub-2",
            "work that did land",
            &branches[0].placement(&base_sha),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    let runner = fx.runner(placed);
    runner.retire_an_empty_tree("s-parent-sub-1");
    runner.retire_an_empty_tree("s-parent-sub-2");
    assert!(!empty.exists(), "a tree with nothing in it is retired");
    assert!(
        !git_ok(
            &root,
            &["rev-parse", "--verify", "--quiet", "agent/never-committed"]
        ),
        "and its branch goes with it"
    );
    assert!(
        branches[0].worktree.exists(),
        "a child that left a commit keeps its tree: that commit is the only copy"
    );
    assert!(git_ok(
        &root,
        &["rev-parse", "--verify", "--quiet", &branches[0].branch]
    ));
}

/// The same empty tree, and a daemon that is stopping: it stays. A stop is the daemon's ending and
/// not the child's - its row keeps saying `running` and the next daemon resumes it INTO this tree -
/// so an empty tree at that moment is a child that has not written anything yet, not debris. The
/// other half of the rule is above: a child that ended on its own still has its empty tree retired.
#[test]
fn a_daemon_that_is_stopping_does_not_retire_a_running_childs_empty_tree() {
    let Some(fx) = Fixture::new("reap-empty-stopping") else {
        return;
    };
    let (root, base_sha, _branches) = repo_with_children(fx.dir.path(), &[]);
    let reading = root.join("worktrees").join("still-reading");
    let branch = "agent/still-reading".to_string();
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            reading.to_str().expect("a utf-8 temp path"),
            "-b",
            &branch,
            "main",
        ],
    );
    let placed: Vec<PlacedChild> = [PlacedChild::of(
        "s-parent-sub-1",
        "reading the tree",
        &WorktreePlacement {
            path: reading.display().to_string(),
            branch: branch.clone(),
            base_sha,
            main_tree: false,
        },
    )]
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(
        placed.len(),
        1,
        "the fixture records the child: with no placed child the retire is a no-op and this test \
         would pass for the wrong reason"
    );
    let runner = fx.runner(placed);
    // The orderly stop, before the child's turn winds down.
    fx.registry.close();
    runner.retire_an_empty_tree("s-parent-sub-1");
    assert!(
        reading.exists(),
        "a stop removed the worktree the next daemon resumes this child into"
    );
    assert!(
        git_ok(&root, &["rev-parse", "--verify", "--quiet", &branch]),
        "and the branch stays with it: the child's own session ends its branch, not the daemon's stop"
    );
}

/// A branch with nothing on it is refused by name, and leaves no row: a child in a VM commits inside the VM's copy and
/// one whose work was never committed leaves the branch where it started, and reading the head with a default made
/// either a review row whose `head_sha` was the base.
#[test]
fn a_branch_with_no_commit_of_its_own_is_refused_by_name_and_leaves_no_row() {
    let Some(fx) = Fixture::new("empty-branch") else {
        return;
    };
    let (root, base_sha, _branches) = repo_with_children(fx.dir.path(), &[]);
    // The worktree `task_start` would have made, on a branch that never got a commit.
    let empty = root.join("worktrees").join(SLUG);
    let empty_branch = format!("agent/{SLUG}");
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            empty.to_str().expect("a utf-8 temp path"),
            "-b",
            &empty_branch,
            "main",
        ],
    );
    // And a second child whose branch this host no longer has - the worktree swept away.
    let gone = root.join("worktrees").join("gone");
    let gone_branch = "agent/gone".to_string();
    git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            gone.to_str().expect("a utf-8 temp path"),
            "-b",
            &gone_branch,
            "main",
        ],
    );
    std::fs::write(gone.join("a.txt"), "its own\n").expect("write");
    git(&gone, &["add", "-A"]);
    git(&gone, &["commit", "-qm", "the child's work"]);
    git(
        &root,
        &["worktree", "remove", "--force", gone.to_str().unwrap()],
    );
    git(&root, &["branch", "-D", &gone_branch]);

    let handle = "s-parent-sub-1";
    let other = "s-parent-sub-2";
    let at_base = WorktreePlacement {
        path: empty.display().to_string(),
        branch: empty_branch.clone(),
        base_sha: base_sha.clone(),
        main_tree: false,
    };
    let missing = WorktreePlacement {
        path: empty.display().to_string(),
        branch: gone_branch.clone(),
        base_sha: base_sha.clone(),
        main_tree: false,
    };
    let placed: Vec<PlacedChild> = [
        PlacedChild::of(handle, "the ask", &at_base),
        PlacedChild::of(other, "the other ask", &missing),
    ]
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(placed.len(), 2, "both children are worktree children");
    let runner = fx.runner(placed);

    let why = runner
        .finished(handle)
        .expect_err("a branch with no commit of its own is not queued");
    assert!(
        why.contains(&empty_branch) && why.contains("no commit of its own"),
        "{why}"
    );
    let why = runner
        .finished(other)
        .expect_err("a branch this host does not have is not queued");
    assert!(
        why.contains(&gone_branch) && why.contains("is not in"),
        "{why}"
    );

    runner.enqueue_finished(handle);
    runner.enqueue_finished(other);
    assert!(
        fx.store().review_rows(None).expect("reads").is_empty(),
        "a branch with nothing on it leaves no queue row"
    );
    assert!(!heard_about(&fx.parent, handle));
    let said = warning(&fx.parent, "merge_not_queued").expect("said out loud");
    assert!(said.contains("no commit of its own"), "{said}");
    assert!(warning(&fx.parent, "merge_queued").is_none());
    // Nothing was deleted on the way: the branch `task_start` made is still there, at its base.
    assert!(git_ok(
        &root,
        &["rev-parse", "--verify", "--quiet", &empty_branch]
    ));
}

/// A second finish of one child is one row.
#[test]
fn a_second_finish_of_one_child_is_one_row() {
    let Some(fx) = Fixture::new("twice") else {
        return;
    };
    let (_root, base_sha, branches) =
        repo_with_children(fx.dir.path(), &[(SLUG, "ONE\ntwo\nthree\n")]);
    let handle = "s-parent-sub-1";
    let placed = PlacedChild::of(handle, "the ask", &branches[0].placement(&base_sha))
        .expect("a worktree child is recorded");
    let runner = fx.runner(vec![placed]);
    runner.enqueue_finished(handle);
    runner.enqueue_finished(handle);
    let rows = fx.store().review_rows(None).expect("reads");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].id, handle);
}

/// A later commit puts the branch back in line. The queue writes a row's head once at enqueue and `insert or ignore` silences later enqueues, so a withdrawn row must be re-asked when the child commits again.
#[test]
fn a_later_commit_puts_a_withdrawn_row_back_in_line() {
    let Some(fx) = Fixture::new("later") else {
        return;
    };
    let (_root, base_sha, branches) =
        repo_with_children(fx.dir.path(), &[(SLUG, "ONE\ntwo\nthree\n")]);
    let child = &branches[0];
    let handle = "s-parent-sub-1";
    let placed = PlacedChild::of(handle, "the ask", &child.placement(&base_sha))
        .expect("a worktree child is recorded");
    let runner = fx.runner(vec![placed]);
    runner.enqueue_finished(handle);
    let s = fx.store();
    let row = s.review_row(handle).expect("reads").expect("the row");
    assert_eq!(row.state, ReviewState::Waiting);
    assert_eq!(row.head_sha, child.sha);
    // What the queue does to a branch it finds nothing to review on - and the row is then
    // terminal, which is the whole of the trap: nothing re-opens it.
    s.move_review(
        handle,
        ReviewState::Waiting,
        ReviewState::Withdrawn,
        &Move::new("queue", "nothing was committed on it"),
        2,
    )
    .expect("withdraws");
    std::fs::write(child.worktree.join("b.txt"), "later\n").expect("write");
    git(&child.worktree, &["add", "-A"]);
    git(&child.worktree, &["commit", "-qm", "the later work"]);
    let later = sha(&child.worktree, "HEAD");
    assert_ne!(later, child.sha);
    runner.enqueue_finished(handle);
    let rows = fx.store().review_rows(None).expect("reads");
    assert_eq!(rows.len(), 1, "one child is one row: {rows:?}");
    assert_eq!(rows[0].state, ReviewState::Waiting, "{rows:?}");
    assert_eq!(
        rows[0].head_sha, later,
        "the row carries the head the branch is at"
    );
}

/// A daemon with no `--store` refuses by name rather than dropping the branch.
#[test]
fn a_daemon_with_no_store_refuses_by_name() {
    let Some(mut fx) = Fixture::new("no-store") else {
        return;
    };
    let (root, base_sha, branches) =
        repo_with_children(fx.dir.path(), &[(SLUG, "ONE\ntwo\nthree\n")]);
    let child = &branches[0];
    let handle = "s-parent-sub-1";
    fx.cfg.store = None;
    let placed = PlacedChild::of(handle, "the ask", &child.placement(&base_sha))
        .expect("a worktree child is recorded");
    let runner = fx.runner(vec![placed]);
    let why = runner
        .finished(handle)
        .expect_err("a daemon with no queue must not answer `queued`");
    assert!(
        why.contains("--store") && why.contains(&child.branch),
        "{why}"
    );
    runner.enqueue_finished(handle);
    let said = warning(&fx.parent, "merge_not_queued").expect("said out loud");
    assert!(said.contains("--store"), "{said}");
    assert!(warning(&fx.parent, "merge_queued").is_none());
    assert!(child.worktree.exists());
    assert!(git_ok(
        &root,
        &["rev-parse", "--verify", "--quiet", &child.branch]
    ));
}

/// The per-project option, at the end that reaches a model: a review the queue could not run,
/// handed to the project's main session, is told to that session once, naming the row, the branch,
/// the worktree and the operator's door. A review merely blocked tells the project nothing.
#[test]
fn a_review_handed_to_the_project_is_told_once_and_a_blocked_one_is_not() {
    let Some(f) = Fixture::in_a_checkout("handover") else {
        return;
    };
    let s = f.store();
    for (id, handed) in [("m-handed", true), ("m-blocked", false)] {
        s.enqueue_review(
            &NewReview {
                id: id.into(),
                repository: "/the/repository".into(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-parent".into(),
                branch: format!("agent/{id}"),
                worktree: Some(format!("/w/worktrees/{id}")),
                base_sha: "base".into(),
                head_sha: "head".into(),
                brief: "the ask".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .expect("the row");
        let why = if handed {
            format!(
                "{}: the review could not run (no reviewer could start)",
                crate::mergequeue::HANDED_TO_PROJECT
            )
        } else {
            "no reviewer could start".to_string()
        };
        assert!(
            s.move_review(
                id,
                ReviewState::Waiting,
                ReviewState::Blocked,
                &Move::new("queue", why).set("failure", "no reviewer could start"),
                2,
            )
            .unwrap()
        );
    }
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions
        .held("s-parent")
        .expect("the project's own session");
    let notices = project.handover_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let said = &notices[0];
    assert!(
        said.contains("`agent/m-handed`") && said.contains("`m-handed`"),
        "{said}"
    );
    assert!(said.contains("/w/worktrees/m-handed"), "{said}");
    assert!(said.contains("/queue approve m-handed"), "{said}");
    assert!(project.handover_notices().is_empty(), "said ONCE");
}

/// Three rows of one firecode refusal are one notice; a fourth row of the same cause, told after
/// them, gets its own paragraph and names none of the three.
#[test]
fn entries_of_one_cause_are_one_notice_and_a_group_that_grew_says_only_the_new_one() {
    let Some(f) = Fixture::in_a_checkout("one-cause") else {
        return;
    };
    let s = f.store();
    let refusal = "io: refusing to copy /home/dead/Projects/letibot: it weighs 72.8 GiB after \
                   excluding [target, .claude/worktrees, node_modules, .git/worktrees], and the \
                   ceiling is 8.0 GiB";
    let hand_over = |id: &str, head: &str| {
        let head_sha = format!("{head}0000000000000000000000000000000000");
        s.enqueue_review(
            &NewReview {
                id: id.into(),
                repository: "/the/repository".into(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-parent".into(),
                branch: format!("agent/{id}"),
                worktree: Some(format!("/w/worktrees/{id}")),
                base_sha: "base".into(),
                head_sha: head_sha.clone(),
                brief: "the ask".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .expect("the row");
        let why = format!(
            "{}: the review could not run",
            crate::mergequeue::HANDED_TO_PROJECT
        );
        let spent = crate::mergequeue::notices::attempts_spent(
            3,
            &head_sha,
            &[format!(
                "the reviewer's VM did not start - firecode: {refusal}"
            )],
            true,
        );
        assert!(
            s.move_review(
                id,
                ReviewState::Waiting,
                ReviewState::Blocked,
                &Move::new("queue", why).set("failure", spent),
                2,
            )
            .unwrap()
        );
    };
    for (id, head) in [("m-a", "aaaaaaa"), ("m-b", "bbbbbbb"), ("m-c", "ccccccc")] {
        hand_over(id, head);
    }
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions
        .held("s-parent")
        .expect("the project's own session");
    let said = project.handover_notices();
    assert_eq!(said.len(), 1, "one cause is one notice: {said:#?}");
    for id in ["m-a", "m-b", "m-c"] {
        assert!(
            said[0].contains(&format!("`/queue approve {id}`"))
                && said[0].contains(&format!("`agent/{id}`")),
            "`{id}`: {}",
            said[0]
        );
    }
    assert_eq!(
        said[0].matches("it weighs 72.8 GiB").count(),
        1,
        "{}",
        said[0]
    );
    assert!(project.handover_notices().is_empty(), "said ONCE");

    hand_over("m-d", "ddddddd");
    let again = project.handover_notices();
    assert_eq!(again.len(), 1, "{again:#?}");
    let row = s.review_row("m-d").unwrap().expect("the new row");
    assert_eq!(again[0], crate::mergequeue::notices::handed_over(&row));
    for told in ["m-a", "m-b", "m-c"] {
        assert!(!again[0].contains(told), "`{told}`: {}", again[0]);
    }
    assert!(project.handover_notices().is_empty());
}

/// A landing of this tree that stopped is told to its root session once, as one row: the row, its
/// state, the queue's evidence and the next step.
#[test]
fn a_stuck_landing_is_told_to_its_root_session_once_with_the_next_step() {
    let Some(f) = Fixture::in_a_checkout("stuck-told") else {
        return;
    };
    let s = f.store();
    s.enqueue_review(
        &NewReview {
            id: "r-poll".into(),
            repository: "/the/repository".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: "s-parent".into(),
            branch: "agent/poll-pty".into(),
            worktree: None,
            base_sha: "base".into(),
            head_sha: "head".into(),
            brief: "the ask".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            evidence: String::new(),
        },
        "test",
        1,
    )
    .unwrap();
    assert!(
        s.move_review(
            "r-poll",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("test", "claimed"),
            2,
        )
        .unwrap()
    );
    assert!(
        s.approve_review(
            "r-poll",
            &Approval {
                expect: ReviewState::Reviewing,
                expect_owner: None,
                reviewed_sha: "head".into(),
                reviewed_base: String::new(),
                by: "reviewer:sub-1".into(),
                reasons: vec!["fine".into()],
                files: vec![],
                commands: vec![],
                why: "accepted".into(),
                merge_id: "m-poll".into(),
            },
            3,
        )
        .unwrap()
    );
    for (from, to) in [
        (MergeState::Queued, MergeState::Gating),
        (MergeState::Gating, MergeState::LandedLocal),
    ] {
        assert!(
            s.move_merge(
                "m-poll",
                from,
                to,
                &Move::new("queue", "the push FAILED: remote: Permission denied"),
                4,
            )
            .unwrap()
        );
    }
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions
        .held("s-parent")
        .expect("the project's own session");
    let said = project.queue_emergency_notices();
    assert_eq!(said.len(), 1, "one row: {said:#?}");
    for part in [
        "m-poll",
        "agent/poll-pty",
        "landed_local",
        "Permission denied",
        "Next: ",
    ] {
        assert!(said[0].contains(part), "`{part}`: {}", said[0]);
    }
    assert!(project.queue_emergency_notices().is_empty(), "told ONCE");
}

/// A row of this tree behind a red target of ANOTHER repository is told to its root session once:
/// the target, why it is red, the fix's state, the row and the next step.
#[test]
fn a_row_behind_a_red_target_is_told_to_its_root_session_once_with_the_cause() {
    use letibot_tokencore::store::{HealthState, MergeGateOutcome, MergeGateStep, TargetHealth};
    let Some(f) = Fixture::in_a_checkout("behind-told") else {
        return;
    };
    let s = f.store();
    s.set_target_health(
        &TargetHealth {
            repository: "/the/repository".into(),
            target: "master".into(),
            sha: "a78a7406ffffffffffffffffffffffffffffffff".into(),
            state: HealthState::Red,
            checked_ms: 1,
            evidence: "the gate failed".into(),
            gate_steps: vec![MergeGateStep {
                command: "cargo build".into(),
                outcome: MergeGateOutcome::Failed,
                output: "error[E0596]: cannot borrow `fd` as mutable\n".into(),
                started_ms: 0,
                elapsed_ms: 0,
            }],
        },
        "test",
    )
    .unwrap();
    s.enqueue_review(
        &NewReview {
            id: "r-poll".into(),
            repository: "/the/repository".into(),
            target: "master".into(),
            kind: ReviewKind::Branch,
            session_id: "s-parent".into(),
            branch: "agent/poll-pty".into(),
            worktree: None,
            base_sha: "base".into(),
            head_sha: "head".into(),
            brief: "the ask".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            evidence: String::new(),
        },
        "test",
        1,
    )
    .unwrap();
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions
        .held("s-parent")
        .expect("the project's own session");
    let said: Vec<String> = project
        .queue_emergency_notices()
        .into_iter()
        .filter(|n| n.starts_with("[queue waits]"))
        .collect();
    assert_eq!(said.len(), 1, "one row: {said:#?}");
    for part in [
        "`master`",
        "a78a7406",
        "cannot borrow `fd`",
        "waits for its reviewer",
        "`r-poll`",
        "Next: ",
    ] {
        assert!(said[0].contains(part), "`{part}`: {}", said[0]);
    }
    assert!(
        !project
            .queue_emergency_notices()
            .iter()
            .any(|n| n.starts_with("[queue waits]")),
        "told ONCE"
    );
}

/// A red target is told to the project's root session's model once, the failing step and the end of
/// its output first. The review of the red tip, blocked, is told the same way; a subagent and the
/// review queue's own session are told nothing.
#[test]
fn a_red_target_is_told_to_the_projects_root_session_once_with_the_failing_step_first() {
    use letibot_tokencore::store::{HealthState, MergeGateOutcome, MergeGateStep, TargetHealth};
    let Some(f) = Fixture::new("red-told") else {
        return;
    };
    let (root, _base, _) = repo_with_children(f.dir.path(), &[]);
    let repository = std::fs::canonicalize(&root).unwrap().display().to_string();
    let sha = "8b9366aa12ffffffffffffffffffffffffffffff".to_string();
    let s = f.store();
    s.set_target_health(
        &TargetHealth {
            repository: repository.clone(),
            target: "main".into(),
            sha: sha.clone(),
            state: HealthState::Red,
            checked_ms: 1,
            evidence: "`scripts/merge_gate.sh` failed".into(),
            gate_steps: vec![
                MergeGateStep {
                    command: "cargo fmt --check".into(),
                    outcome: MergeGateOutcome::Passed,
                    output: String::new(),
                    started_ms: 0,
                    elapsed_ms: 0,
                },
                MergeGateStep {
                    command: "scripts/merge_gate.sh".into(),
                    outcome: MergeGateOutcome::Failed,
                    output: "running: cargo test\nmerge gate: FAIL: the corpus got worse".into(),
                    started_ms: 0,
                    elapsed_ms: 0,
                },
            ],
        },
        "test",
    )
    .unwrap();
    s.enqueue_review(
        &NewReview {
            id: "red-main-old".into(),
            repository: repository.clone(),
            target: "main".into(),
            kind: ReviewKind::Target,
            session_id: String::new(),
            branch: "main".into(),
            worktree: None,
            base_sha: String::new(),
            head_sha: sha.clone(),
            brief: "red".into(),
            priority: MergePriority::Urgent,
            fixes: None,
            evidence: String::new(),
        },
        "test",
        1,
    )
    .unwrap();
    assert!(
        s.move_review(
            "red-main-old",
            ReviewState::Waiting,
            ReviewState::Blocked,
            &Move::new("queue", "blocked")
                .set("failure", "git checkout: fatal: unable to read tree"),
            2,
        )
        .unwrap()
    );
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions
        .held("s-parent")
        .expect("the project's own session");
    let notices = project.queue_emergency_notices();
    assert_eq!(notices.len(), 2, "{notices:#?}");
    let red = &notices[0];
    assert!(red.starts_with("EMERGENCY"), "{red}");
    let step = red
        .find("`scripts/merge_gate.sh`")
        .expect("the failing step");
    let tail = red.find("FAIL: the corpus got worse").expect("its tail");
    let policy = red.find("Nothing lands").expect("then the policy");
    assert!(
        step < tail && tail < policy,
        "the step and its tail FIRST: {red}"
    );
    assert!(red.contains("`queue`"), "how to get out: {red}");
    let blocked = &notices[1];
    assert!(
        blocked.contains("red-main-old") && blocked.contains("unable to read tree"),
        "{blocked}"
    );
    assert!(project.queue_emergency_notices().is_empty(), "told ONCE");
    // A restart forgets nothing it said: the daemon's memory gone, the store's `queue_told` rows are
    // what keep it once.
    project.gate_told.clear();
    assert!(
        project.queue_emergency_notices().is_empty(),
        "told once across a restart too"
    );
    // Green again is said once, and only to a session that was told it was red.
    let mut green = s.target_health(&repository, "main").unwrap().unwrap();
    green.state = HealthState::Green;
    s.set_target_health(&green, "test").unwrap();
    let said = project.queue_emergency_notices();
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].contains("green again"), "{}", said[0]);
    assert!(project.queue_emergency_notices().is_empty(), "once");
    // And the daemon's door rings exactly the repository's root: `s-elsewhere` is held by the same
    // registry and is no session of this repository.
    let door = crate::mergequeue::RegistryDoor {
        registry: f.registry.clone(),
        store_path: f.db.clone(),
    };
    let rang = crate::mergequeue::serve::QueueDoor::ring_repository(&door, &repository)
        .expect("the project's root is rung");
    assert!(
        rang.contains("s-parent") && !rang.contains("s-elsewhere"),
        "{rang}"
    );
    assert!(
        crate::mergequeue::serve::QueueDoor::ring_repository(&door, "/no/such/repository").is_err(),
        "a repository with no root here rings nobody, and says so"
    );
}

// ===== A refusal, at the end that reaches a model =====

/// A `--no-queue` daemon tells its sessions' models nothing about the queue: not the red target, not the target with no
/// gate, not a branch handed back. The store is the same one a daemon that serves the queues is told from, so the
/// assertions are about the flag. No vocabulary is needed, and this test runs no turn.
#[test]
fn a_no_queue_daemon_tells_its_sessions_nothing_about_the_queues() {
    use letibot_tokencore::store::{HealthState, MergeGateOutcome, MergeGateStep, TargetHealth};
    let dir = TempDir::new("letibot-no-queue-notices");
    let db = dir.path().join("sessions.db");
    let (root, _base, _) = repo_with_children(dir.path(), &[]);
    let repository = std::fs::canonicalize(&root).unwrap().display().to_string();
    // The serving daemon's project session is the `[queue] owner` that hears the queue.
    std::fs::write(
        dir.path().join("leticode.toml"),
        "[queue]\nowner = \"s-proj\"\n",
    )
    .expect("the project file");
    let mut cfg = Config::for_this_box(dir.path());
    cfg.store = Some(db.clone());
    // The point an unseen project gets is `automode`, which needs an authorisation oracle; this
    // test is about the queue, not the point, so it stands where it always did.
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    let parts = Parts::load(&cfg).expect("the byte vocabulary needs no apparatus");
    let s = Store::open(&db).expect("the store opens");

    // A red target, with the failing step a real gate would have left.
    s.set_target_health(
        &TargetHealth {
            repository: repository.clone(),
            target: "main".into(),
            sha: "8b9366aa12ffffffffffffffffffffffffffffff".into(),
            state: HealthState::Red,
            checked_ms: 1,
            evidence: "`scripts/merge_gate.sh` failed".into(),
            gate_steps: vec![MergeGateStep {
                command: "scripts/merge_gate.sh".into(),
                outcome: MergeGateOutcome::Failed,
                output: "merge gate: FAIL".into(),
                started_ms: 0,
                elapsed_ms: 0,
            }],
        },
        "test",
    )
    .unwrap();
    // And a second target with no gate declared, which is `Harness::queue_notices`'s notice.
    s.set_target_health(
        &TargetHealth {
            repository: repository.clone(),
            target: "next".into(),
            sha: "1111111111111111111111111111111111111111".into(),
            state: HealthState::Blocked,
            checked_ms: 2,
            evidence: format!(
                "{}: no `## Merge gate` section in AGENTS.md",
                crate::mergequeue::WAITING_FOR_GATE
            ),
            gate_steps: vec![],
        },
        "test",
    )
    .unwrap();
    // One session's rows each: the waiting one, and one the queue handed back to it.
    let rows = |session: &str| {
        let waiting = format!("waiting-{session}");
        s.enqueue_review(
            &NewReview {
                id: waiting.clone(),
                repository: repository.clone(),
                target: "next".into(),
                kind: ReviewKind::Branch,
                session_id: session.into(),
                branch: format!("agent/{session}"),
                worktree: None,
                base_sha: "base".into(),
                head_sha: "head".into(),
                brief: "the ask".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .unwrap();
        let handed = format!("handed-{session}");
        s.enqueue_review(
            &NewReview {
                id: handed.clone(),
                repository: repository.clone(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: session.into(),
                branch: format!("agent/{session}-handed"),
                worktree: None,
                base_sha: "base".into(),
                head_sha: "head".into(),
                brief: "the ask".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .unwrap();
        assert!(
            s.move_review(
                &handed,
                ReviewState::Waiting,
                ReviewState::Blocked,
                &Move::new(
                    "queue",
                    format!(
                        "{}: no reviewer could start",
                        crate::mergequeue::HANDED_TO_PROJECT
                    )
                ),
                2,
            )
            .unwrap()
        );
    };
    rows("s-pkg");
    rows("s-proj");

    // The package's daemon first: while every notice below is still DUE in this store.
    let pkg_registry = SessionRegistry::new();
    pkg_registry
        .create("s-pkg", "", SessionWiring::default())
        .expect("the package's session registers");
    let mut pkg_cfg = cfg.clone();
    pkg_cfg.session_id = "s-pkg".into();
    pkg_cfg.serve_queues = false;
    let mut package =
        Sessions::open_first(&parts, pkg_cfg, pkg_registry).expect("the package's session opens");
    {
        let package = package.held("s-pkg").expect("the package's session");
        assert!(
            package.queue_emergency_notices().is_empty(),
            "a --no-queue daemon tells its model nothing about a red main"
        );
        assert!(
            package.queue_notices().is_empty(),
            "nor that its target has no gate"
        );
        assert!(
            package.handover_notices().is_empty(),
            "nor that a branch was handed back to it"
        );
    }

    // The same store, a daemon that serves the queues: all three ARE due, so the three
    // assertions above are the flag's and not the fixture's.
    let proj_registry = SessionRegistry::new();
    proj_registry
        .create("s-proj", "", SessionWiring::default())
        .expect("the project's session registers");
    let mut proj_cfg = cfg.clone();
    proj_cfg.session_id = "s-proj".into();
    let mut project =
        Sessions::open_first(&parts, proj_cfg, proj_registry).expect("the project's session opens");
    let project = project.held("s-proj").expect("the project's session");
    let said = project.queue_emergency_notices();
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].starts_with("EMERGENCY"), "{}", said[0]);
    let no_gate = project.queue_notices();
    assert_eq!(no_gate.len(), 1, "{no_gate:#?}");
    assert!(
        no_gate[0].contains("no `Merge gate` section"),
        "{}",
        no_gate[0]
    );
    let handed = project.handover_notices();
    assert_eq!(handed.len(), 1, "{handed:#?}");
    assert!(handed[0].contains("agent/s-proj-handed"), "{}", handed[0]);
}

/// A review row of the child `s-parent-sub-1`, under this fixture's `s-parent`, with the child's
/// session row naming its parent: the root is only reachable by walking the store, so a row written
/// as its own root would pass whether the walk worked or not.
fn a_childs_review(s: &Store, id: &str, branch: &str, worktree: &str) {
    s.put_session(&letibot_tokencore::store::SessionRecord {
        id: id.into(),
        title: None,
        model_id: String::new(),
        dialect_sha: String::new(),
        workspace_root: String::new(),
        owner: String::new(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: Some("s-parent".into()),
    })
    .expect("the child's session row");
    s.enqueue_review(
        &NewReview {
            id: id.into(),
            repository: "/the/repository".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: id.into(),
            branch: branch.into(),
            worktree: Some(worktree.into()),
            base_sha: "base".into(),
            head_sha: "head".into(),
            brief: "the ask".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            evidence: String::new(),
        },
        "test",
        1,
    )
    .expect("the row");
}

/// A reviewer's `reject`, handed in at the desk and served by the review pool, whose `deliver` is
/// exactly what `Harness::serve_reviews` wires: [`HarnessTaskRunner::send`] on the daemon's
/// registry. Three passes, so a delivery that repeated would be seen.
fn refuse(fx: &Fixture, id: &str, reasons: &[&str]) {
    let s = fx.store();
    assert!(
        s.move_review(
            id,
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("e2e", "claimed")
                .set("owner", "e2e")
                .set("reviewer", "s-gk-sub-1"),
            2,
        )
        .unwrap()
    );
    let desk = letibot_tools::builtins::verdict::ReviewDesk::new();
    // A real directory, because `verdict` asks whether the tree a reviewer was given is still
    // there: a fixture naming "" would assert a verdict about a tree that does not exist, which is
    // now a WAIT.
    let judged_tree = letibot_testenv::temp_dir();
    desk.opened(
        "s-gk",
        "s-gk-sub-1",
        id,
        letibot_tools::gatekeeper::ReviewRequest {
            brief: "the ask".into(),
            branch: format!("agent/{id}"),
            base_sha: "base".into(),
            cut_from: String::new(),
            head_sha: "head".into(),
            cwd: judged_tree.display().to_string(),
            test_changes: letibot_tools::gatekeeper::TestChanges::default(),
        },
    );
    desk.submit(
        "s-gk-sub-1",
        letibot_tools::gatekeeper::Submission {
            decision: letibot_tools::gatekeeper::Decision::Reject,
            reasons: reasons.iter().map(|r| r.to_string()).collect(),
            looked_at: Default::default(),
            test_verdicts: Vec::new(),
        },
    )
    .expect("the verdict is taken");
    let runner = fx.runner(Vec::new());
    let deliver = |to: &str, text: &str| runner.send(to, text);
    let registry = fx.registry.clone();
    let events = {
        let registry = registry.clone();
        move |e: SessionEvent| {
            registry.broadcast(e);
        }
    };
    let settings = |_: &Path| Ok(crate::mergequeue::settings::QueueSettings::default());
    let pool = crate::mergequeue::review::Pool {
        store: &s,
        runner: &runner,
        desk: &desk,
        host: "s-gk",
        me: "e2e",
        placement: crate::sessions::gatekeeper::ReviewerPlacement::Host,
        events: &events,
        warn: &|_: &str, e| events(e),
        deliver: &deliver,
        // The daemon's own liveness door, as `Harness::serve_reviews` wires it.
        live: &|id: &str| crate::mergequeue::session_is_live(&registry, id),
        settings: &settings,
        // A directory of this fixture's own, named as the queue's is: `sweep_clones` refuses any
        // other name, so no test can point a sweep at the box's real clone directory.
        clones: fx.dir.path().join(crate::mergequeue::review::CLONES_DIR),
        reviewer_skills: &[],
        machines: crate::mergequeue::review::hosts::ReviewHosts::new(),
        reviewer_hosts: Some(vec!["local".to_string()]),
        slots: &Vec::new,
        claude: None,
        layers: None,
    };
    for _ in 0..3 {
        crate::mergequeue::review::serve(&pool).expect("a pass");
    }
    assert_eq!(
        s.review_row(id).unwrap().unwrap().state,
        ReviewState::Rejected
    );
}

/// Every message a hub's queue holds, drained, which is what the session's own reader does with it:
/// a `Message` here is a turn the model runs about it.
fn queued_messages(hub: &Hub) -> Vec<String> {
    std::iter::from_fn(|| hub.try_command())
        .filter_map(|c| match c.kind {
            letibot_sessionlog::CommandKind::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

/// A refusal reaches the live child that wrote the branch as a message on its own queue, the door
/// `task_message` uses, so the child's model hears the reviewer's reasons and nothing else does.
/// Once, over three passes.
#[test]
fn a_refusal_is_queued_to_the_live_child_that_wrote_the_branch() {
    let Some(fx) = Fixture::new("refusal-child") else {
        return;
    };
    let child = fx
        .registry
        .create("s-parent-sub-1", "", SessionWiring::default())
        .expect("the child registers");
    a_childs_review(
        &fx.store(),
        "s-parent-sub-1",
        "agent/s-parent-sub-1",
        "/w/worktrees/the-child",
    );
    refuse(
        &fx,
        "s-parent-sub-1",
        &["the retry is not bounded: `loop` can run for ever"],
    );

    let heard = queued_messages(&child);
    assert_eq!(heard.len(), 1, "one refusal is one message: {heard:?}");
    for asked in [
        "Your branch `agent/s-parent-sub-1` was REFUSED",
        "the retry is not bounded: `loop` can run for ever",
        "/w/worktrees/the-child",
    ] {
        assert!(
            heard[0].contains(asked),
            "`{asked}` is missing from: {}",
            heard[0]
        );
    }
    assert!(
        queued_messages(&fx.parent).is_empty(),
        "the root is the FALLBACK, not a second audience"
    );
    assert!(queued_messages(&fx.elsewhere).is_empty());
    assert!(warning(&fx.parent, "refusal_undelivered").is_none());
}

/// When the child's session has closed, the refusal is queued to the session that enqueued it (the
/// project's root, found by walking the store) as a message its model runs a turn about, not a pane
/// row and not a `!` line on a head: the child that finished is the party most likely to be gone.
#[test]
fn a_refusal_is_queued_to_the_root_when_the_child_has_closed() {
    let Some(fx) = Fixture::new("refusal-root") else {
        return;
    };
    // The child's session ended: registered once, closed since.
    let child = fx
        .registry
        .create("s-parent-sub-1", "", SessionWiring::default())
        .expect("the child registers");
    child.close();
    a_childs_review(
        &fx.store(),
        "s-parent-sub-1",
        "agent/s-parent-sub-1",
        "/w/worktrees/the-child",
    );
    refuse(
        &fx,
        "s-parent-sub-1",
        &["the test it added asserts nothing"],
    );

    let heard = queued_messages(&fx.parent);
    assert_eq!(heard.len(), 1, "one delivery, to the root: {heard:?}");
    for asked in [
        "a child you started (`s-parent-sub-1`)",
        "could not be told",
        "the test it added asserts nothing",
        "/w/worktrees/the-child",
        "`/queue approve s-parent-sub-1`",
    ] {
        assert!(
            heard[0].contains(asked),
            "`{asked}` is missing from: {}",
            heard[0]
        );
    }
    assert!(queued_messages(&fx.elsewhere).is_empty());
    assert!(warning(&fx.parent, "refusal_undelivered").is_none());
}

/// A review the queue could not run, of a child's branch, under `merge_via_session`, reaches the child's root: the
/// queue rings the project session the row's tree walks up to, and that session's model is told once. This is the row
/// as `enqueue_finished` writes it.
#[test]
fn a_blocked_childs_review_is_rung_and_told_to_its_root_once() {
    let Some(fx) = Fixture::new("handover-child") else {
        return;
    };
    let (root, _base_sha, branches) =
        repo_with_children(fx.dir.path(), &[(SLUG, "ONE\ntwo\nthree\n")]);
    let repo = std::fs::canonicalize(&root).unwrap();
    let handle = "s-parent-sub-1";
    let s = fx.store();
    // The project session is seated in the repository: a queue's raise reaches only the hubs of
    // that repository's sessions (and the queue's board), never every hub of the daemon.
    s.put_session(&letibot_tokencore::store::SessionRecord {
        id: "s-parent".into(),
        title: None,
        model_id: String::new(),
        dialect_sha: String::new(),
        workspace_root: repo.display().to_string(),
        owner: String::new(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: None,
    })
    .expect("the project session's row");
    a_childs_review(
        &s,
        handle,
        &branches[0].branch,
        &branches[0].worktree.display().to_string(),
    );
    s.move_review(
        handle,
        ReviewState::Waiting,
        ReviewState::Waiting,
        &Move::new("e2e", "resolved")
            .set("repository", repo.display().to_string())
            .set("head_sha", branches[0].sha.clone()),
        2,
    )
    .unwrap();
    let me = LeaseClaim {
        owner: "e2e/1/1".into(),
        pid: 1,
        host: "e2e".into(),
        build: "e2e".into(),
    };
    s.acquire_queue_lease(&repo.display().to_string(), &me, 1, u64::MAX / 2)
        .expect("the lease");
    let q = RepoQueue::new(
        s,
        repo.clone(),
        Arc::new(QueueEnv {
            me,
            gate: Arc::new(GreenGate),
            door: Arc::new(crate::mergequeue::RegistryDoor {
                registry: fx.registry.clone(),
                store_path: fx.db.clone(),
            }),
            // This queue starts no reviewer (the row is claimed and nobody serves it), so there
            // is no desk to ask about a verdict.
            desk: None,
            settings: Arc::new(|_| {
                Ok(crate::mergequeue::settings::QueueSettings {
                    merge_via_session: true,
                    ..Default::default()
                })
            }),
            landing_root: crate::mergequeue::serve::tests::test_landing_root(),
            gate_deadline: std::time::Duration::from_secs(60),
            gate_setup_deadline: crate::mergequeue::gate::GATE_SETUP_DEADLINE,
            gate_lock: None,
            review_deadline_ms: crate::mergequeue::serve::REVIEW_DEADLINE_MS,
            // Nobody starts a reviewer here, so the claim is blocked on the next pass.
            reviewer_start_grace_ms: 0,
            idle: std::time::Duration::from_millis(10),
            reviewers_at_once: None,
            hosts: crate::mergequeue::review::hosts::ReviewHosts::new(),
            reviewer_hosts: Some(vec!["local".to_string()]),
            claude: None,
        }),
    );
    passes(&q, 1);
    std::thread::sleep(std::time::Duration::from_millis(5));
    passes(&q, 3);
    let r = fx.store().review_row(handle).unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Blocked, "{r:?}");
    assert!(
        r.evidence.starts_with(crate::mergequeue::HANDED_TO_PROJECT)
            && r.evidence
                .contains("the project session `s-parent` was rung"),
        "the ROOT was rung, not the child the row names: {}",
        r.evidence
    );
    let blocked = warning(&fx.parent, "queue_blocked").expect("raised for the operator");
    assert!(blocked.contains("which is told next"), "{blocked}");

    let mut sessions = Sessions::open_first(&fx.parts, fx.cfg.clone(), fx.registry.clone())
        .expect("the session opens");
    let project = sessions
        .held("s-parent")
        .expect("the project's own session");
    let notices = project.handover_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].contains(&format!("`{}`", branches[0].branch))
            && notices[0].contains(&format!("/queue approve {handle}")),
        "{}",
        notices[0]
    );
    assert!(project.handover_notices().is_empty(), "said ONCE");
}

/// A one-org folder session muting one repository: its red and its parked Target review are not
/// told, the other repository's are, and the session's own branch review in the muted repository
/// still is.
#[test]
fn a_muted_repository_of_a_folder_is_not_told_but_the_sessions_own_branch_review_is() {
    use letibot_tokencore::store::{HealthState, TargetHealth};
    let Some(mut f) = Fixture::new("mute-told") else {
        return;
    };
    let org = f.dir.path().join("stroppy-io");
    let child = |name: &str, url: &str| {
        let p = org.join(name);
        std::fs::create_dir_all(&p).unwrap();
        git(&p, &["init", "-q", "-b", "main"]);
        git(&p, &["remote", "add", "origin", url]);
        std::fs::canonicalize(p).unwrap().display().to_string()
    };
    let kept = child("stroppy", "https://github.com/stroppy-io/stroppy.git");
    let muted = child(
        "stroppy-rust",
        "https://github.com/stroppy-io/stroppy-rust.git",
    );
    f.cfg.workspace = org.clone();
    let file = f.dir.path().join("leticode.toml");
    std::fs::write(
        &file,
        "[queue]\nmute = [\"stroppy-rust\", \"gone\"]\nowner = \"s-parent\"\n",
    )
    .unwrap();
    f.cfg.leticode = crate::leticode_config::LeticodeConfig::load(&file).expect("parses");
    let s = f.store();
    let sha = "8b9366aa12ffffffffffffffffffffffffffffff".to_string();
    for repository in [&kept, &muted] {
        s.set_target_health(
            &TargetHealth {
                repository: repository.clone(),
                target: "main".into(),
                sha: sha.clone(),
                state: HealthState::Red,
                checked_ms: 1,
                evidence: "`scripts/merge_gate.sh` failed".into(),
                gate_steps: Vec::new(),
            },
            "test",
        )
        .unwrap();
    }
    let blocked = |id: &str, repository: &str, kind: ReviewKind, session: &str| {
        s.enqueue_review(
            &NewReview {
                id: id.into(),
                repository: repository.into(),
                target: "main".into(),
                kind,
                session_id: session.into(),
                branch: "main".into(),
                worktree: None,
                base_sha: String::new(),
                head_sha: sha.clone(),
                brief: "red".into(),
                priority: MergePriority::Urgent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .unwrap();
        assert!(
            s.move_review(
                id,
                ReviewState::Waiting,
                ReviewState::Blocked,
                &Move::new("queue", "blocked").set("failure", "it conflicts"),
                2,
            )
            .unwrap()
        );
    };
    blocked("t-muted", &muted, ReviewKind::Target, "");
    blocked("b-muted", &muted, ReviewKind::Branch, "s-parent");
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions.held("s-parent").expect("the project's session");
    let notices = project.queue_emergency_notices();
    assert_eq!(notices.len(), 2, "{notices:#?}");
    assert!(
        notices[0].starts_with("EMERGENCY") && notices[0].contains(&kept),
        "{}",
        notices[0]
    );
    assert!(
        !notices.iter().any(|n| n.contains("t-muted")),
        "the muted repository's Target review is not told: {notices:#?}"
    );
    assert!(
        notices[1].contains("b-muted"),
        "the session's own branch review is: {}",
        notices[1]
    );
    // Green again for the muted repository stays silent too.
    let mut green = s.target_health(&muted, "main").unwrap().unwrap();
    green.state = HealthState::Green;
    s.set_target_health(&green, "test").unwrap();
    assert!(project.queue_emergency_notices().is_empty());
}

#[test]
fn a_mute_name_matches_a_directory_name_or_the_key_and_a_typo_is_found() {
    let keys = vec![
        "/w/stroppy-io/stroppy".to_string(),
        "/w/stroppy-io/stroppy-rust".to_string(),
    ];
    let m = |s: &str| vec![s.to_string()];
    assert!(crate::mergequeue::is_muted(&keys[1], &m("stroppy-rust")));
    assert!(crate::mergequeue::is_muted(
        &keys[1],
        &m("/w/stroppy-io/stroppy-rust")
    ));
    assert!(!crate::mergequeue::is_muted(&keys[0], &m("stroppy-rust")));
    let mute = vec!["stroppy-rust".to_string(), "stroppy-rsut".to_string()];
    assert_eq!(
        crate::mergequeue::unknown_mutes(&keys, &mute),
        ["stroppy-rsut"]
    );
}

/// `/listen -REPO` from the notice's hint stops the next red of that repository and not of the
/// other, and a new session of the same folder inherits it from the store.
#[test]
fn a_listen_mute_stops_that_repositorys_next_red_and_a_new_session_inherits_it() {
    use letibot_tokencore::store::{HealthState, TargetHealth};
    let Some(mut f) = Fixture::new("listen-told") else {
        return;
    };
    let org = f.dir.path().join("stroppy-io");
    let child = |name: &str, url: &str| {
        let p = org.join(name);
        std::fs::create_dir_all(&p).unwrap();
        git(&p, &["init", "-q", "-b", "main"]);
        git(&p, &["remote", "add", "origin", url]);
        std::fs::canonicalize(p).unwrap().display().to_string()
    };
    let a = child("a", "https://github.com/stroppy-io/a.git");
    let b = child("b", "https://github.com/stroppy-io/b.git");
    f.cfg.workspace = org.clone();
    let s = f.store();
    let red = |repository: &str, sha: &str| {
        s.set_target_health(
            &TargetHealth {
                repository: repository.into(),
                target: "main".into(),
                sha: sha.into(),
                state: HealthState::Red,
                checked_ms: 1,
                evidence: "`scripts/merge_gate.sh` failed".into(),
                gate_steps: Vec::new(),
            },
            "test",
        )
        .unwrap();
    };
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions.held("s-parent").expect("the project's session");
    red(&a, "1111111111111111111111111111111111111111");
    let first = project.queue_emergency_notices();
    assert!(first[0].contains("/listen -a"), "the hint: {}", first[0]);
    let said = project.listen_verb(&["-a".into()]);
    assert!(said.ok, "{:?}", said.lines);
    red(&a, "2222222222222222222222222222222222222222");
    red(&b, "3333333333333333333333333333333333333333");
    let next = project.queue_emergency_notices();
    assert_eq!(next.len(), 1, "{next:#?}");
    assert!(
        next[0].contains(&b) && !next[0].contains(&format!("in {a}")),
        "{}",
        next[0]
    );
    // A session opened later in the same folder reads the same set.
    assert_eq!(
        crate::mergequeue::listen::effective(Some(&f.store()), &org, &[]),
        ["a"]
    );
}

/// `letibot --listen` writes the store before any session exists, so the first queue pass of a
/// fresh session already skips the muted repository.
#[test]
fn the_launcher_flag_reaches_the_store_before_the_first_queue_pass() {
    use letibot_tokencore::store::{HealthState, TargetHealth};
    let Some(mut f) = Fixture::new("listen-flag") else {
        return;
    };
    let org = f.dir.path().join("stroppy-io");
    let child = |name: &str| {
        let p = org.join(name);
        std::fs::create_dir_all(&p).unwrap();
        git(&p, &["init", "-q", "-b", "main"]);
        git(
            &p,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://github.com/stroppy-io/{name}.git"),
            ],
        );
        std::fs::canonicalize(p).unwrap().display().to_string()
    };
    let a = child("a");
    let b = child("b");
    f.cfg.workspace = org.clone();
    let code = crate::cli::listen_offline(&f.cfg, &f.store(), &["-b".to_string()]).unwrap();
    assert_eq!(code, 0);
    let s = f.store();
    for repository in [&a, &b] {
        s.set_target_health(
            &TargetHealth {
                repository: repository.clone(),
                target: "main".into(),
                sha: "8b9366aa12ffffffffffffffffffffffffffffff".into(),
                state: HealthState::Red,
                checked_ms: 1,
                evidence: "`scripts/merge_gate.sh` failed".into(),
                gate_steps: Vec::new(),
            },
            "test",
        )
        .unwrap();
    }
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions.held("s-parent").expect("the project's session");
    let told = project.queue_emergency_notices();
    assert_eq!(told.len(), 1, "{told:#?}");
    assert!(told[0].contains(&a), "{}", told[0]);
}

// ===== What the author of a branch is told about its row =====

/// The author of a branch hears what became of it, once each: the queue took it, a reviewer is on
/// it, the gate is running it, and it landed. Two passes of the door say one state once, and the
/// verdict is NOT repeated here - a verdict has its own door to the session that made the branch.
#[test]
fn the_author_of_a_branch_is_told_what_became_of_it_once_per_move() {
    let Some(f) = Fixture::in_a_checkout("lifecycle-once") else {
        return;
    };
    let t0 = crate::mergequeue::gate::now_ms();
    let s = f.store();
    s.enqueue_review(
        &NewReview {
            id: "r-life".into(),
            repository: "/the/repository".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: "s-parent".into(),
            branch: "agent/life".into(),
            worktree: None,
            base_sha: "base".into(),
            head_sha: "head".into(),
            brief: "the ask".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            evidence: String::new(),
        },
        "test",
        t0,
    )
    .unwrap();
    assert!(
        s.move_review(
            "r-life",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("queue", "claimed for review at head by test"),
            t0 + 1,
        )
        .unwrap()
    );
    assert!(
        s.approve_review(
            "r-life",
            &Approval {
                expect: ReviewState::Reviewing,
                expect_owner: None,
                reviewed_sha: "head".into(),
                reviewed_base: String::new(),
                by: "reviewer:sub-1".into(),
                reasons: vec!["fine".into()],
                files: vec![],
                commands: vec![],
                why: "accepted".into(),
                merge_id: "m-life".into(),
            },
            t0 + 2,
        )
        .unwrap()
    );
    for (from, to, why) in [
        (
            MergeState::Queued,
            MergeState::Gating,
            "the gate is running",
        ),
        (
            MergeState::Gating,
            MergeState::Landed,
            "landed at deadbeef on `main`",
        ),
    ] {
        assert!(
            s.move_merge("m-life", from, to, &Move::new("queue", why), t0 + 3)
                .unwrap()
        );
    }
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions.held("s-parent").expect("the project's session");
    let said = project.review_lifecycle_notices();
    assert_eq!(said.len(), 4, "took, started, gated, landed: {said:#?}");
    for part in [
        "took `agent/life` for review",
        "a reviewer is on `agent/life` now",
        "the gate is running `agent/life`",
        "`agent/life` landed",
    ] {
        assert!(said.iter().any(|t| t.contains(part)), "`{part}`: {said:#?}");
    }
    assert!(
        said.iter().all(|t| !t.contains("approved")),
        "a verdict is said by the verdict's own door: {said:#?}"
    );
    assert!(
        project.review_lifecycle_notices().is_empty(),
        "said ONCE, whatever the pass count"
    );
}

/// A branch held by its reviewer's model limit is told to its author in the queue's own words, and
/// the review that starts when the limit lifts says the two are one story. The key is the MOVE, so
/// a second `reviewing` is news again - a state already said is not the same move twice.
#[test]
fn a_limit_wait_and_the_review_that_follows_are_told_once_each() {
    use crate::mergequeue::notices;
    let Some(f) = Fixture::in_a_checkout("lifecycle-limit") else {
        return;
    };
    let t0 = crate::mergequeue::gate::now_ms();
    let s = f.store();
    s.enqueue_review(
        &NewReview {
            id: "r-lim".into(),
            repository: "/the/repository".into(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: "s-parent".into(),
            branch: "agent/lim".into(),
            worktree: None,
            base_sha: "base".into(),
            head_sha: "head".into(),
            brief: "the ask".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            evidence: String::new(),
        },
        "test",
        t0,
    )
    .unwrap();
    let r = s.review_row("r-lim").unwrap().unwrap();
    let limited = notices::limit_wait(&r, "glm-coding/glm-5.3", "22:36:16 UTC");
    let lifted = notices::limit_lifted(&r, Some("glm-coding/glm-5.3"));
    for (from, to, why) in [
        (
            ReviewState::Waiting,
            ReviewState::Reviewing,
            "claimed for review at head by test",
        ),
        (
            ReviewState::Reviewing,
            ReviewState::Waiting,
            limited.as_str(),
        ),
        (ReviewState::Waiting, ReviewState::Waiting, lifted.as_str()),
        (
            ReviewState::Waiting,
            ReviewState::Reviewing,
            "claimed for review at head by test, after waiting",
        ),
    ] {
        assert!(
            s.move_review("r-lim", from, to, &Move::new("queue", why), t0 + 1)
                .unwrap()
        );
    }
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions.held("s-parent").expect("the project's session");
    let said = project.review_lifecycle_notices();
    // The birth, the first review, the wait, and the review that started when it lifted. The note
    // written on the waiting row is not a state and is not said.
    assert_eq!(said.len(), 4, "{said:#?}");
    assert!(
        said.iter()
            .any(|t| t.contains("waiting for a model limit to lift")),
        "the wait, in the queue's own words: {said:#?}"
    );
    assert!(
        said.iter()
            .any(|t| t.contains("the usage limit that held it has lifted")),
        "the second review says what it waited for: {said:#?}"
    );
    // The key is the move, not the state: `reviewing` twice is two moves and both are said.
    assert_eq!(
        said.iter()
            .filter(|t| t.contains("a reviewer is on `agent/lim` now"))
            .count(),
        2,
        "{said:#?}"
    );
    assert!(
        project.review_lifecycle_notices().is_empty(),
        "said ONCE - the key is the transition, not its words"
    );
}

/// The day this door reads is the STORE's bound, not a filter over the whole table: a branch whose
/// last move is older than the day is not read at all, and a landing that moves today is its
/// author's news even though the approval it was born of is two days old - the age read there is
/// the merge row's own, and its author is a point read of the review row.
#[test]
fn the_day_is_the_stores_bound_and_a_landing_today_keeps_its_author() {
    let Some(f) = Fixture::in_a_checkout("lifecycle-day") else {
        return;
    };
    let now = crate::mergequeue::gate::now_ms();
    let day: u64 = 24 * 60 * 60 * 1000;
    let two_days_ago = now - 2 * day;
    let s = f.store();
    let enqueue = |id: &str, branch: &str, at: u64| {
        s.enqueue_review(
            &NewReview {
                id: id.into(),
                repository: "/the/repository".into(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-parent".into(),
                branch: branch.into(),
                worktree: None,
                base_sha: "base".into(),
                head_sha: "head".into(),
                brief: "the ask".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            at,
        )
        .unwrap();
    };
    let reviewing = Move::new("queue", "claimed for review at head by test");
    // A branch whose whole life is older than the day.
    enqueue("r-stale", "agent/stale", two_days_ago);
    assert!(
        s.move_review(
            "r-stale",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &reviewing,
            two_days_ago + 1,
        )
        .unwrap()
    );
    // A branch approved two days ago whose LANDING moves today.
    enqueue("r-landed", "agent/landed", two_days_ago);
    assert!(
        s.move_review(
            "r-landed",
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &reviewing,
            two_days_ago + 1,
        )
        .unwrap()
    );
    assert!(
        s.approve_review(
            "r-landed",
            &Approval {
                expect: ReviewState::Reviewing,
                expect_owner: None,
                reviewed_sha: "head".into(),
                reviewed_base: String::new(),
                by: "reviewer:sub-1".into(),
                reasons: vec![],
                files: vec![],
                commands: vec![],
                why: "accepted".into(),
                merge_id: "m-landed".into(),
            },
            two_days_ago + 2,
        )
        .unwrap()
    );
    assert!(
        s.move_merge(
            "m-landed",
            MergeState::Queued,
            MergeState::Gating,
            &Move::new("queue", "the gate is running"),
            now - 1000,
        )
        .unwrap()
    );
    let mut sessions = Sessions::open_first(&f.parts, f.cfg.clone(), f.registry.clone())
        .expect("the session opens");
    let project = sessions.held("s-parent").expect("the project's session");
    let said = project.review_lifecycle_notices();
    assert_eq!(
        said.len(),
        1,
        "today's move of the landing, and nothing of the branch that closed two days ago: {said:#?}"
    );
    assert!(
        said[0].contains("the gate is running `agent/landed`"),
        "{}",
        said[0]
    );
}

/// The door asks the store for a DAY. Nothing deletes a queue row, so the unbounded reading is the
/// whole of the box's history on every wake of every session - and the two shapes answer the same
/// rows, so no store can tell them apart. This reads the source at compile time, and the guard
/// below fails loudly if the door moved rather than passing on an empty slice.
#[test]
fn the_lifecycle_door_asks_the_store_for_a_day() {
    let src = include_str!("queue.rs");
    let start = src
        .find("pub fn review_lifecycle_notices(&mut self)")
        .expect("the lifecycle door - it moved, and this census is blind until it is found");
    let rest = &src[start + 1..];
    let end = rest.find("\n    pub fn ").unwrap_or(rest.len());
    let body = &rest[..end];
    assert!(
        body.contains("now_ms().saturating_sub(day_ms)"),
        "the door still reads a day at all: {body}"
    );
    for asked in ["review_rows_since(since)", "merge_rows_since(since)"] {
        assert!(body.contains(asked), "the door must ask `{asked}`: {body}");
    }
    for whole in ["review_rows(None)", "merge_rows(None)"] {
        assert!(
            !body.contains(whole),
            "`{whole}` is every row the box ever wrote: {body}"
        );
    }
}

// ===== `[queue] owner`: the one session a project's queue news reaches =====

/// A project folder with one repository and a red target, plus a `leticode.toml` naming (or
/// never naming) the only session its queue news may reach, and two stored sessions of it.
fn an_owned_project(tag: &str, owner: Option<&str>) -> (TempDir, PathBuf, String) {
    use letibot_tokencore::store::{HealthState, TargetHealth};
    let dir = TempDir::new(&format!("letibot-owner-{tag}"));
    let db = dir.path().join("sessions.db");
    let (root, _base, _) = repo_with_children(dir.path(), &[]);
    let repository = std::fs::canonicalize(&root).unwrap().display().to_string();
    let text = match owner {
        Some(owner) => format!("[queue]\nserve = [\"repo\"]\nowner = \"{owner}\"\n"),
        None => "[queue]\nserve = [\"repo\"]\n".to_string(),
    };
    std::fs::write(dir.path().join("leticode.toml"), text).expect("the project file");
    let s = Store::open(&db).expect("the store opens");
    s.set_target_health(
        &TargetHealth {
            repository: repository.clone(),
            target: "main".into(),
            sha: "8b9366aa12ffffffffffffffffffffffffffffff".into(),
            state: HealthState::Red,
            checked_ms: 1,
            evidence: "`scripts/merge_gate.sh` failed".into(),
            gate_steps: Vec::new(),
        },
        "test",
    )
    .unwrap();
    for (id, title) in [("s-letibot", "letibot"), ("s-artifacts", "artifacts")] {
        s.put_session(&letibot_tokencore::store::SessionRecord {
            id: id.into(),
            title: Some(title.into()),
            model_id: String::new(),
            dialect_sha: String::new(),
            workspace_root: dir.path().display().to_string(),
            owner: String::new(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    }
    (dir, db, repository)
}

/// One session of that folder, opened on the shared store.
fn an_owned_session<'a>(
    parts: &'a Parts,
    dir: &Path,
    db: &Path,
    id: &str,
    title: &str,
) -> (Sessions<'a>, Arc<SessionRegistry>) {
    let registry = SessionRegistry::new();
    let mut cfg = Config::for_this_box(dir);
    cfg.store = Some(db.to_path_buf());
    cfg.session_id = id.into();
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    registry
        .create(id, title, Sessions::wiring(&cfg))
        .expect("the session registers");
    let sessions = Sessions::open_first(parts, cfg, registry.clone()).expect("the session opens");
    (sessions, registry)
}

/// `queue status` is the explicit door and stays open to every session: it is what a session
/// asks for itself, not news pushed at it.
fn status_of(db: &Path, dir: &Path, session: &str, registry: Arc<SessionRegistry>) -> String {
    let desk = crate::mergequeue::desk::SessionQueue::new(
        db.to_path_buf(),
        session.into(),
        dir.to_path_buf(),
        registry,
    );
    letibot_tools::builtins::queue::QueueDesk::status(&desk, false, None)
        .expect("queue status answers")
}

/// A red target's notice goes to the session `[queue] owner` names and to nobody else of the
/// daemon; the other session's `queue status` still answers it.
#[test]
fn only_the_named_owner_hears_a_red_target_and_the_other_asks_status() {
    let (dir, db, repository) = an_owned_project("told", Some("letibot"));
    let parts = {
        let mut cfg = Config::for_this_box(dir.path());
        cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
        Parts::load(&cfg).expect("the byte vocabulary needs no apparatus")
    };

    let (mut a, _reg_a) = an_owned_session(&parts, dir.path(), &db, "s-letibot", "letibot");
    let a = a.held("s-letibot").expect("A is open");
    let said = a.queue_emergency_notices();
    assert_eq!(said.len(), 1, "{said:#?}");
    assert!(said[0].starts_with("EMERGENCY"), "{}", said[0]);

    let (mut b, reg_b) = an_owned_session(&parts, dir.path(), &db, "s-artifacts", "artifacts");
    let b = b.held("s-artifacts").expect("B is open");
    assert!(
        b.queue_emergency_notices().is_empty(),
        "B is not the owner, so the red target is not B's news"
    );
    assert!(b.queue_notices().is_empty());
    assert!(b.handover_notices().is_empty());
    assert!(b.review_lifecycle_notices().is_empty());
    let status = status_of(&db, dir.path(), "s-artifacts", reg_b);
    assert!(status.contains("the gate is red"), "{status}");

    // The daemon's door: the warning, the words and the bell reach the owner alone.
    let registry = SessionRegistry::new();
    let a_hub = registry
        .create("s-letibot", "letibot", SessionWiring::default())
        .unwrap();
    let b_hub = registry
        .create("s-artifacts", "artifacts", SessionWiring::default())
        .unwrap();
    let door = crate::mergequeue::RegistryDoor {
        registry: registry.clone(),
        store_path: db.clone(),
    };
    let heard = |hub: &Hub, code: &str| {
        hub.retained()
            .iter()
            .any(|e| matches!(&e.event, SessionEvent::Warning { code: c, .. } if c == code))
    };
    QueueDoor::announce_to(
        &door,
        &repository,
        SessionEvent::warning("target_red", "EMERGENCY"),
    );
    assert!(
        heard(&a_hub, "target_red"),
        "the owner's hub carries the alert"
    );
    assert!(
        !heard(&b_hub, "target_red"),
        "no other hub of the daemon does"
    );
    QueueDoor::announce(
        &door,
        SessionEvent::warning("merge_queue_store_error", "the store is busy"),
    );
    assert!(heard(&a_hub, "merge_queue_store_error"));
    assert!(!heard(&b_hub, "merge_queue_store_error"));
    let told = QueueDoor::deliver_repository(&door, &repository, "EMERGENCY: main is RED")
        .expect("the owner is told in words");
    assert!(
        told.contains("s-letibot") && !told.contains("s-artifacts"),
        "{told}"
    );
    let rang = QueueDoor::ring_repository(&door, &repository).expect("the owner is rung");
    assert!(
        rang.contains("s-letibot") && !rang.contains("s-artifacts"),
        "{rang}"
    );
    assert_eq!(
        QueueDoor::repository_roots(&door, &repository),
        vec!["s-letibot".to_string()],
        "the owner is the repository's only root that hears the queue"
    );
}

/// With no `[queue] owner`, no session of the daemon hears the queue: not the notice, not the
/// warning, not a delivered word or a bell. The queue's own status still answers.
#[test]
fn without_an_owner_no_session_hears_the_queue_and_status_still_answers() {
    let (dir, db, repository) = an_owned_project("none", None);
    let parts = {
        let mut cfg = Config::for_this_box(dir.path());
        cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
        Parts::load(&cfg).expect("the byte vocabulary needs no apparatus")
    };

    for (id, title) in [("s-letibot", "letibot"), ("s-artifacts", "artifacts")] {
        let (mut s, _reg) = an_owned_session(&parts, dir.path(), &db, id, title);
        let h = s.held(id).expect("the session is open");
        assert!(
            h.queue_emergency_notices().is_empty(),
            "{id} hears a red target with no `[queue] owner`"
        );
        assert!(h.queue_notices().is_empty(), "{id}");
        assert!(h.handover_notices().is_empty(), "{id}");
        assert!(h.review_lifecycle_notices().is_empty(), "{id}");
        assert!(h.stuck_census().is_none(), "{id}");
    }

    let registry = SessionRegistry::new();
    let a_hub = registry
        .create("s-letibot", "letibot", SessionWiring::default())
        .unwrap();
    let b_hub = registry
        .create("s-artifacts", "artifacts", SessionWiring::default())
        .unwrap();
    let door = crate::mergequeue::RegistryDoor {
        registry: registry.clone(),
        store_path: db.clone(),
    };
    QueueDoor::announce_to(
        &door,
        &repository,
        SessionEvent::warning("target_red", "EMERGENCY"),
    );
    QueueDoor::announce(
        &door,
        SessionEvent::warning("merge_queue_store_error", "the store is busy"),
    );
    let any_warning = |hub: &Hub| {
        hub.retained()
            .iter()
            .any(|e| matches!(&e.event, SessionEvent::Warning { .. }))
    };
    assert!(!any_warning(&a_hub) && !any_warning(&b_hub));
    assert!(
        QueueDoor::deliver_repository(&door, &repository, "EMERGENCY: main is RED").is_err(),
        "nobody is told in words"
    );
    assert!(
        QueueDoor::ring_repository(&door, &repository).is_err(),
        "nobody is rung"
    );
    assert!(QueueDoor::repository_roots(&door, &repository).is_empty());

    let status = status_of(&db, dir.path(), "s-artifacts", registry);
    assert!(status.contains("the gate is red"), "{status}");
}

/// `owner` names a session by id as well as by its `/rename` title.
#[test]
fn the_owner_may_name_the_session_by_id() {
    let (dir, db, _repository) = an_owned_project("id", Some("s-letibot"));
    let parts = {
        let mut cfg = Config::for_this_box(dir.path());
        cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
        Parts::load(&cfg).expect("the byte vocabulary needs no apparatus")
    };
    let (mut a, _ra) = an_owned_session(&parts, dir.path(), &db, "s-letibot", "letibot");
    let said = a
        .held("s-letibot")
        .expect("A is open")
        .queue_emergency_notices();
    assert_eq!(said.len(), 1, "{said:#?}");
    let (mut b, _rb) = an_owned_session(&parts, dir.path(), &db, "s-artifacts", "artifacts");
    assert!(
        b.held("s-artifacts")
            .expect("B is open")
            .queue_emergency_notices()
            .is_empty()
    );
}
