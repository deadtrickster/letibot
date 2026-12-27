//! The review queue's reviewers, served on the daemon's own clock - `Sessions::serve_reviews`
//! through the review queue's session (`gatekeeper::SESSION`), against a temp store. It needs the
//! vocabulary GGUF and skips without it; `LETIBOT_REQUIRE_APPARATUS=1` refuses the skip.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use letibot_sessionlog::registry::Registry;
use letibot_tokencore::store::{
    LeaseClaim, MergePriority, MergeState, Move, NewReview, ReviewKind, ReviewState, Store,
};
use letibot_tools::builtins::task::{TaskRunner, TaskSpec, TaskStatus};

use super::*;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = letibot_testenv::temp_dir().join(format!(
            "letibot-review-pass-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("the temp dir");
        Self { path }
    }
    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// What a runner was asked to start.
#[derive(Debug, Clone)]
struct Asked {
    prompt: String,
    role: String,
}

/// How a recording runner's children end.
#[derive(Clone)]
enum Ending {
    /// Running for ever.
    Running,
    /// Answered in prose, never handing a verdict in.
    Prose(String),
    /// Gone - a handle the runner no longer knows.
    Gone,
}

struct Recording {
    started: Arc<Mutex<Vec<Asked>>>,
    ending: Ending,
}

impl TaskRunner for Recording {
    fn start(&self, prompt: &str, spec: &TaskSpec) -> Result<String, String> {
        let mut g = self.started.lock().unwrap_or_else(|e| e.into_inner());
        g.push(Asked {
            prompt: prompt.to_string(),
            role: spec.role.clone(),
        });
        Ok(format!("sub-{}", g.len()))
    }

    fn collect(&self, _handle: &str, _timeout: Duration) -> TaskStatus {
        match &self.ending {
            Ending::Running => TaskStatus::Running {
                note: None,
                child: None,
            },
            Ending::Prose(answer) => TaskStatus::Done {
                answer: answer.clone(),
                child: None,
            },
            Ending::Gone => TaskStatus::Unknown,
        }
    }

    fn kill(&self, handle: &str) -> Result<String, String> {
        Ok(format!("{handle} stopped"))
    }
}

struct Fixture {
    _dir: TempDir,
    db: PathBuf,
    /// The repository the rows are about, and a real one - a reviewer's tree is a clone of it
    /// at the row's head, so a fixture with no repository would measure a reviewer that could not
    /// start instead of the review.
    repo: PathBuf,
    cfg: Config,
    registry: Arc<Registry>,
    started: Arc<Mutex<Vec<Asked>>>,
    started_by_the_daemon: Arc<Mutex<Vec<Asked>>>,
    host: String,
}

impl Fixture {
    fn new(tag: &str) -> Option<Self> {
        Self::with_vocab(tag, Some(crate::vocab_gguf()?))
    }

    /// A fixture for a test that asks no model for a token: the byte vocabulary, so what it
    /// measures - a board, a clock, a pass - can be measured on a box with no GGUF.
    fn unlettered(tag: &str) -> Option<Self> {
        Self::with_vocab(tag, None)
    }

    fn with_vocab(tag: &str, gguf: Option<PathBuf>) -> Option<Self> {
        let dir = TempDir::new(tag);
        let repo = crate::mergequeue::serve::tests::repo(dir.path());
        let db = dir.path().join("sessions.db");
        let mut cfg = Config::for_this_box(dir.path());
        cfg.vocab_gguf = gguf;
        // A temp store, never the daemon's own.
        cfg.store = Some(db.clone());
        cfg.session_id = "s-host".into();
        // An unseen project is `automode` now, which needs an authorisation oracle: this fixture
        // is about the review pass, so it stands where it always did.
        cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
        cfg.http_retries = 0;
        // A directory of the fixture's own for the reviewers' clones - `sweep_clones` refuses
        // any other name, and a fixture must never sweep the box's own.
        cfg.review_clones = Some(dir.path().join(crate::mergequeue::review::CLONES_DIR));
        let registry = Registry::new();
        registry
            .create(&cfg.session_id, "", Sessions::wiring(&cfg))
            .expect("the held session registers");
        registry
            .create("s-elsewhere", "", Sessions::wiring(&cfg))
            .expect("another session registers");
        // The queue's session of THIS fixture's daemon - derived from the workspace, which is
        // what `Sessions` will compute for it.
        let host = crate::sessions::gatekeeper::session(&cfg.workspace);
        Some(Self {
            _dir: dir,
            db,
            repo,
            cfg,
            registry,
            started: Arc::new(Mutex::new(Vec::new())),
            started_by_the_daemon: Arc::new(Mutex::new(Vec::new())),
            host,
        })
    }

    fn store(&self) -> Store {
        Store::open(&self.db).expect("the store reopens")
    }

    fn me(&self) -> String {
        crate::mergequeue::lease::this_daemon().owner.clone()
    }

    /// A review row, put up for review and CLAIMED by `owner`, the way the queue's thread does -
    /// and the HEAD it names, which is a real commit on a real branch `agent/<id>`.
    fn claimed(&self, id: &str, brief: &str, owner: &str) -> String {
        let (_wt, base, head) =
            crate::mergequeue::serve::tests::branch(&self.repo, id, &format!("{id}.txt"));
        let s = self.store();
        s.acquire_queue_lease(
            &self.repo.display().to_string(),
            &LeaseClaim {
                owner: owner.into(),
                pid: 1,
                host: "t".into(),
                build: "t".into(),
            },
            1,
            u64::MAX / 2,
        )
        .expect("the lease");
        s.enqueue_review(
            &NewReview {
                id: id.into(),
                repository: self.repo.display().to_string(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: format!("s-{id}"),
                branch: format!("agent/{id}"),
                worktree: None,
                base_sha: base,
                head_sha: head.clone(),
                brief: brief.into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: String::new(),
            },
            "test",
            1,
        )
        .expect("the row");
        assert!(
            s.move_review(
                id,
                ReviewState::Waiting,
                ReviewState::Reviewing,
                &Move::new(owner, "claimed").set("owner", owner),
                2,
            )
            .expect("the claim")
        );
        head
    }

    fn sessions<'p>(&self, parts: &'p Parts, ending: Ending) -> Sessions<'p> {
        let mut sessions = Sessions::open_first(parts, self.cfg.clone(), self.registry.clone())
            .expect("the daemon's own session opens");
        sessions
            .ensure_gatekeeper()
            .expect("the review queue's session opens");
        sessions
            .open
            .get_mut(&self.host)
            .expect("the review queue's session is open")
            .set_subagents_for_test(Arc::new(Recording {
                started: self.started.clone(),
                ending,
            }));
        sessions
            .open
            .get_mut(&self.cfg.session_id)
            .expect("the daemon's own session is open")
            .set_subagents_for_test(Arc::new(Recording {
                started: self.started_by_the_daemon.clone(),
                ending: Ending::Running,
            }));
        sessions
    }

    fn asked(&self) -> Vec<Asked> {
        self.started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A claimed review is the review queue session's own `task` child, bound to the claimed
/// head, and started by the pass with no wake; a second pass starts no second child.
#[test]
fn a_claimed_review_is_spawned_as_the_queue_sessions_own_child() {
    let Some(f) = Fixture::new("due") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    let head = f.claimed("m-mine", "make the reader keep the last record", &f.me());
    let mut sessions = f.sessions(&parts, Ending::Running);
    assert_eq!(sessions.serve_reviews(), 1, "{:?}", f.asked());
    let asked = f.asked();
    assert_eq!(asked[0].role, "gatekeeper");
    assert!(
        asked[0]
            .prompt
            .starts_with(letibot_sessionlog::GATEKEEPER_TITLE_PREFIX)
    );
    assert!(
        asked[0]
            .prompt
            .contains("make the reader keep the last record")
    );
    assert!(
        asked[0].prompt.contains(&format!("...{head}")),
        "the head the claim bound: {}",
        asked[0].prompt
    );
    assert!(
        f.started_by_the_daemon.lock().unwrap().is_empty(),
        "the daemon's own session was asked for nothing"
    );
    assert_eq!(sessions.serve_reviews(), 0, "no second child for one row");
    let row = f.store().review_row("m-mine").unwrap().unwrap();
    assert_eq!(row.state, ReviewState::Reviewing);
    assert_eq!(row.reviewer.as_deref(), Some("sub-1"));
}

/// A row another daemon claimed is not this daemon's to serve.
#[test]
fn a_review_another_daemon_claimed_is_left_alone() {
    let Some(f) = Fixture::new("theirs") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    f.claimed("m-theirs", "not mine", "another-daemon/1/1");
    let mut sessions = f.sessions(&parts, Ending::Running);
    assert_eq!(sessions.serve_reviews(), 0);
    assert!(f.asked().is_empty());
    let row = f.store().review_row("m-theirs").unwrap().unwrap();
    assert!(row.reviewer.is_none(), "{row:?}");
}

/// A verdict handed in approves the head the claim read, and the branch is in the merge queue
/// in the same transaction; the review is judged once.
#[test]
fn a_submitted_verdict_approves_the_bound_head_and_queues_the_landing() {
    use letibot_tools::gatekeeper::{Decision, LookedAt, Submission};
    let Some(f) = Fixture::new("submitted") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    let head = f.claimed("m-mine", "keep the last record", &f.me());
    let mut sessions = f.sessions(&parts, Ending::Running);
    assert_eq!(sessions.serve_reviews(), 1);
    assert_eq!(sessions.fill_gatekeeper_board(), 1);
    parts
        .reviews
        .submit(
            "sub-1",
            Submission {
                decision: Decision::Accept,
                reasons: vec!["the test covers it".into()],
                looked_at: LookedAt {
                    files: vec!["src/reader.rs".into()],
                    commands: vec![format!("git diff base...{head}")],
                },
                test_verdicts: Vec::new(),
            },
        )
        .expect("a reviewer of this queue may hand its verdict in");
    assert_eq!(sessions.serve_reviews(), 0);
    let row = f.store().review_row("m-mine").unwrap().unwrap();
    assert_eq!(row.state, ReviewState::Approved, "{row:?}");
    assert_eq!(row.reviewed_sha.as_deref(), Some(head.as_str()));
    assert_eq!(row.verdict_by.as_deref(), Some("reviewer:sub-1"));
    assert_eq!(row.reasons, vec!["the test covers it"]);
    let merges = f
        .store()
        .merge_rows(Some(&f.repo.display().to_string()))
        .unwrap();
    assert_eq!(merges.len(), 1);
    assert_eq!(merges[0].approved_sha, head);
    assert_eq!(merges[0].state, MergeState::Queued);
    assert_eq!(
        sessions.fill_gatekeeper_board(),
        0,
        "the row comes off the board"
    );
    let refused = parts
        .reviews
        .submit(
            "sub-1",
            Submission {
                decision: Decision::Reject,
                reasons: vec!["on reflection".into()],
                looked_at: LookedAt::default(),
                test_verdicts: Vec::new(),
            },
        )
        .unwrap_err();
    assert!(refused.contains("is not reviewing an entry"), "{refused}");
}

/// A child of another session cannot submit for this queue.
#[test]
fn a_child_of_another_session_cannot_submit_for_this_queue() {
    use letibot_tools::gatekeeper::{Decision, LookedAt, Submission};
    let Some(f) = Fixture::new("foreign") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    let stranger = "s-elsewhere-sub-1";
    f.registry
        .create_under(
            stranger,
            "a child of another tree",
            Sessions::wiring(&f.cfg),
            Some("s-elsewhere".into()),
        )
        .expect("the stranger registers");
    f.claimed("m-mine", "keep the last record", &f.me());
    let mut sessions = f.sessions(&parts, Ending::Running);
    assert_eq!(sessions.serve_reviews(), 1);
    let accept = |why: &str| Submission {
        decision: Decision::Accept,
        reasons: vec![why.into()],
        looked_at: LookedAt::default(),
        test_verdicts: Vec::new(),
    };
    let refused = parts
        .reviews
        .submit(stranger, accept("looks fine from over here"))
        .unwrap_err();
    assert!(refused.contains(stranger) && refused.contains("No verdict was recorded"));
    sessions.serve_reviews();
    assert_eq!(
        f.store().review_row("m-mine").unwrap().unwrap().state,
        ReviewState::Reviewing,
        "nothing moved"
    );
    parts
        .reviews
        .submit("sub-1", accept("the test covers it"))
        .expect("the reviewer that was asked still can");
    sessions.serve_reviews();
    assert_eq!(
        f.store().review_row("m-mine").unwrap().unwrap().state,
        ReviewState::Approved
    );
}

/// An answer in prose is not a verdict: the attempt is counted and the review waits again.
/// The prose carries the words the old closing block was parsed for; a build that read them would
/// approve this branch.
#[test]
fn an_answer_with_no_submission_is_a_counted_attempt() {
    let Some(f) = Fixture::new("prose") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    f.claimed("m-mine", "keep the last record", &f.me());
    let mut sessions = f.sessions(
        &parts,
        Ending::Prose("I read the diff.\n\nverdict: accept\nreasons: - fine".into()),
    );
    assert_eq!(sessions.serve_reviews(), 1);
    sessions.serve_reviews();
    let row = f.store().review_row("m-mine").unwrap().unwrap();
    assert_eq!(row.state, ReviewState::Waiting, "{row:?}");
    assert!(row.verdict.is_none());
    assert_eq!(row.attempts, 1);
    assert!(
        row.failure.contains("review_verdict") && row.failure.contains("sub-1"),
        "{}",
        row.failure
    );
    assert!(
        f.store().merge_rows(None).unwrap().is_empty(),
        "nothing approved"
    );
}

/// A reviewer that vanished is a counted attempt too - the v23 queue wrote
/// nothing for it and spawned another, for ever.
#[test]
fn a_child_that_vanishes_is_a_counted_attempt() {
    let Some(f) = Fixture::new("gone") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    f.claimed("m-mine", "keep the last record", &f.me());
    let mut sessions = f.sessions(&parts, Ending::Gone);
    assert_eq!(sessions.serve_reviews(), 1);
    assert_eq!(
        sessions.serve_reviews(),
        0,
        "no replacement is started by this pass: the row waits for the queue's next claim"
    );
    let row = f.store().review_row("m-mine").unwrap().unwrap();
    assert_eq!(row.state, ReviewState::Waiting, "{row:?}");
    assert_eq!(row.attempts, 1, "counted");
    assert!(row.failure.contains("vanished"), "{}", row.failure);
}

/// The clock is armed, so the pass is reached at all.
#[test]
fn the_daemon_has_a_clock_for_the_store_it_reads() {
    let Some(f) = Fixture::new("clock") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    let mut sessions = f.sessions(&parts, Ending::Running);
    assert!(sessions.next_idle_at().is_some());
    assert!(sessions.reviews_due(), "armed at open to now");
    assert!(!sessions.reviews_due(), "spending it arms the next");
    assert!(sessions.next_idle_at().is_some());
}

/// What a pass can be seen to leave behind: the board's own version, the events on the queue
/// session's log, and the deadline its plan check is armed for.
fn readings(sessions: &Sessions<'_>, f: &Fixture, queue: &str) -> (u64, usize, Option<Instant>) {
    let version = sessions
        .open
        .get(queue)
        .expect("the queue's session is open")
        .board_version();
    let events = f
        .registry
        .get(queue)
        .expect("the queue's session has a hub")
        .census()
        .log_events;
    (version, events, sessions.next_nag_at())
}

/// The pass runs every thirty seconds over a queue that is not moving, and a board that came out
/// the same is neither a write on the session's log nor a reason to arm its check again. The row
/// ARRIVING is the control: that is a write, so "nothing" below is a measurement.
#[test]
fn a_pass_over_a_board_that_did_not_move_writes_nothing() {
    let Some(f) = Fixture::unlettered("unchanged") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    f.claimed("m-mine", "keep the last record", &f.me());
    let mut sessions = f.sessions(&parts, Ending::Running);
    assert_eq!(
        sessions.fill_gatekeeper_board(),
        1,
        "the control: a row that arrived IS a write"
    );
    let settled = readings(&sessions, &f, &f.host);
    assert_eq!(
        sessions.fill_gatekeeper_board(),
        1,
        "the row is still on the board"
    );
    assert_eq!(
        readings(&sessions, &f, &f.host),
        settled,
        "a pass over a board that did not move wrote to the session's log, or re-armed its check"
    );
}

/// `--no-queue`: a daemon with no queue to serve runs no review pass - no clock to spend, no
/// queue session to open, and no board to rewrite. The control is the same fixture with the flag
/// on, which does all three: without it these assertions would be about the fixture.
#[test]
fn a_no_queue_daemon_runs_no_review_pass() {
    let Some(f) = Fixture::unlettered("no-queue") else {
        return;
    };
    let parts = Parts::load(&f.cfg).expect("the vocabulary must load");
    let mut package = f.cfg.clone();
    package.serve_queues = false;
    let mut sessions = Sessions::open_first(&parts, package, f.registry.clone())
        .expect("the daemon's own session opens");
    assert!(
        !sessions.reviews_due(),
        "the review pass is not a no-queue daemon's to run"
    );
    assert!(
        !sessions.ensure_gatekeeper().expect("nothing to open"),
        "no queue, so no queue session"
    );
    assert!(
        f.registry.get(&f.host).is_none(),
        "and nothing else made one"
    );
    assert_eq!(sessions.fill_gatekeeper_board(), 0, "no board to fill");
    assert_eq!(sessions.serve_reviews(), 0, "and no reviewer to start");
    drop(sessions);
    // The control: the same fixture serving the queue opens the session and is due at once.
    let mut serving = f.sessions(&parts, Ending::Running);
    assert!(
        serving.reviews_due(),
        "a daemon that serves the queue looks at its first pass"
    );
    assert!(f.registry.get(&f.host).is_some(), "and has the session");
}
