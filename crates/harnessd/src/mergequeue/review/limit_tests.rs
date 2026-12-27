//! A reviewer whose MODEL refused with a usage limit is not an attempt: nothing about the branch
//! was judged, and the clock that lifts it is the provider's. The row waits for the reset, is
//! claimed again the moment the door says it has room, and a person can start it now.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use letibot_sessionlog::SessionEvent;
use letibot_tokencore::store::{
    LeaseOutcome, MergePriority, Move, NewReview, ReviewKind, ReviewState, Store,
};
use letibot_tools::builtins::task::{TaskRunner, TaskSpec, TaskStatus};
use letibot_tools::builtins::verdict::ReviewDesk;

use super::*;
use crate::mergequeue::gate::{self, GreenGate};
use crate::mergequeue::lease::LEASE_TTL_MS;
use crate::mergequeue::model_limit::{self, WAITING_FOR_LIMIT};
use crate::mergequeue::serve::tests::{Door, TempDir, branch, env, repo};
use crate::mergequeue::serve::{Pass, RepoQueue};
use crate::mergequeue::settings::QueueSettings;
use crate::mergequeue::verbs;
use crate::sessions::gatekeeper::ReviewerPlacement;

const HOST: &str = "s-gatekeeper";
const ID: &str = "pg";
/// The model the reviewer ran on, in `/models` spelling - the same words its own row holds.
const MODEL: &str = "glm-coding/glm-5.3";

/// A placement whose reviewer dies of its model's limit: `start` writes the child's row and the
/// limit a parked session leaves in it - the whole fact the queue reads - and `collect` answers the
/// failure the park ends on. `Next::Runs` survives, so a test sees a second reviewer started.
#[derive(Clone)]
enum Next {
    Limited,
    Runs,
    Quota,
}

struct Placer {
    db: PathBuf,
    script: Mutex<VecDeque<Next>>,
    started: Mutex<Vec<(String, Next)>>,
    specs: Mutex<Vec<TaskSpec>>,
    /// The reset every limited child leaves in its row, ahead of the clock.
    reset_ms: u64,
}

impl Placer {
    fn new(db: PathBuf, script: &[Next], reset_ms: u64) -> Self {
        Placer {
            db,
            script: Mutex::new(script.iter().cloned().collect()),
            started: Mutex::new(Vec::new()),
            specs: Mutex::new(Vec::new()),
            reset_ms,
        }
    }
    fn started(&self) -> usize {
        self.started.lock().unwrap().len()
    }
    /// Exactly what `Harness::save_limit_state` leaves on a session it is parking: the row it is
    /// parked on, and the model with its reset. The queue reads THIS, not the failure's words.
    fn write_the_park(&self, handle: &str) -> Result<(), String> {
        let store = Store::open(&self.db).map_err(|e| e.to_string())?;
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: handle.to_string(),
                title: None,
                model_id: MODEL.into(),
                dialect_sha: "d".into(),
                workspace_root: "/tmp".into(),
                owner: "operator:test".into(),
                approvers: vec![],
                role: Some("reviewer".into()),
                parent_session_id: Some(HOST.into()),
            })
            .map_err(|e| e.to_string())?;
        let state = serde_json::json!({
            "park": {
                "until_ms": self.reset_ms,
                "reset_ms": self.reset_ms,
                "model": MODEL,
                "said": "you have hit your weekly limit",
            },
            "limited": { MODEL: self.reset_ms },
        });
        store
            .set_limit_state(handle, Some(&state.to_string()))
            .map_err(|e| e.to_string())
    }
}

impl TaskRunner for Placer {
    fn start(&self, _prompt: &str, spec: &TaskSpec) -> Result<String, String> {
        self.specs.lock().unwrap().push(spec.clone());
        let next = self
            .script
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Next::Runs);
        let handle = {
            let mut started = self.started.lock().unwrap();
            let h = format!("{HOST}-sub{}", started.len() + 1);
            started.push((h.clone(), next.clone()));
            h
        };
        if matches!(next, Next::Limited) {
            self.write_the_park(&handle)?;
        }
        Ok(handle)
    }
    fn collect(&self, handle: &str, _timeout: std::time::Duration) -> TaskStatus {
        match self
            .started
            .lock()
            .unwrap()
            .iter()
            .find(|(h, _)| h == handle)
            .map(|(_, n)| n.clone())
        {
            Some(Next::Limited) => TaskStatus::Failed {
                why:
                    "the model is limited until 22:36:16 UTC; the session is parked and continues \
                      there"
                        .into(),
            },
            Some(Next::Runs) => TaskStatus::Running {
                note: None,
                child: None,
            },
            Some(Next::Quota) => TaskStatus::Failed {
                why: "http 429: balance exhausted / no resource package - top up (1113)".into(),
            },
            None => TaskStatus::Unknown,
        }
    }
}

/// The queue, the reviewers' host and every warning either raised.
struct World {
    tag: String,
    _dir: TempDir,
    db: PathBuf,
    door: Arc<Door>,
    queue: RepoQueue,
    desk: ReviewDesk,
    placer: Placer,
    raised: Arc<Mutex<Vec<(String, String)>>>,
}

impl World {
    fn new(tag: &str, script: &[Next], reset_ms: u64) -> Self {
        let dir = TempDir::new(&format!("limit-{tag}"));
        let repo = repo(&dir.0);
        let (wt, base, head) = branch(&repo, ID, "pg.txt");
        let db = dir.0.join("sessions.db");
        let store = Store::open(&db).unwrap();
        store
            .enqueue_review(
                &NewReview {
                    id: ID.into(),
                    repository: repo.display().to_string(),
                    target: "main".into(),
                    kind: ReviewKind::Branch,
                    session_id: format!("s-{ID}"),
                    branch: format!("agent/{ID}"),
                    worktree: Some(wt.display().to_string()),
                    base_sha: base,
                    head_sha: head,
                    brief: "fix the two panics".into(),
                    priority: MergePriority::Subagent,
                    fixes: None,
                    evidence: "enqueued".into(),
                },
                "test",
                gate::now_ms(),
            )
            .unwrap();
        let door = Arc::new(Door::default());
        let e = env(Arc::new(GreenGate), door.clone(), tag);
        assert!(matches!(
            store
                .acquire_queue_lease(
                    &repo.display().to_string(),
                    &e.me,
                    gate::now_ms(),
                    LEASE_TTL_MS
                )
                .unwrap(),
            LeaseOutcome::Held { .. }
        ));
        let queue = RepoQueue::new(store, repo.clone(), e);
        let placer = Placer::new(db.clone(), script, reset_ms);
        World {
            tag: tag.to_string(),
            _dir: dir,
            db,
            door,
            queue,
            desk: ReviewDesk::new(),
            placer,
            raised: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn me(&self) -> String {
        format!("test/{}", self.tag)
    }
    fn store(&self) -> Store {
        Store::open(&self.db).unwrap()
    }
    fn row(&self) -> letibot_tokencore::store::ReviewRow {
        self.store().review_row(ID).unwrap().unwrap()
    }
    /// One pass of the queue's own thread: deadlines, the limit's early lift, claims.
    fn queue_pass(&self) {
        let stop = AtomicBool::new(false);
        assert_ne!(self.queue.settle(&stop).unwrap(), Pass::LostLease);
    }
    /// One pass of the reviewers' host.
    fn serve(&self) {
        let store = self.store();
        let raised = self.raised.clone();
        let events = move |e: SessionEvent| {
            if let SessionEvent::Warning { code, detail, .. } = e {
                raised.lock().unwrap().push((code, detail));
            }
        };
        let deliver = |_: &str, _: &str| -> Result<String, String> { Ok("told".into()) };
        let settings = |_: &Path| Ok(QueueSettings::default());
        let me = self.me();
        let pool = Pool {
            store: &store,
            runner: &self.placer,
            desk: &self.desk,
            host: HOST,
            me: &me,
            placement: ReviewerPlacement::Host,
            events: &events,
            warn: &|_: &str, e| events(e),
            deliver: &deliver,
            live: &|_: &str| false,
            settings: &settings,
            clones: self._dir.0.join(CLONES_DIR),
            reviewer_skills: &[],
            machines: crate::mergequeue::review::hosts::ReviewHosts::new(),
            reviewer_hosts: Some(vec!["local".to_string()]),
            slots: &|| Vec::new(),
            claude: None,
            layers: None,
            door: None,
        };
        serve(&pool).unwrap();
    }
    /// Claim, start a reviewer and collect its death: the row is waiting on its model's limit.
    fn one_limited_reviewer(&self) {
        self.queue_pass();
        assert_eq!(self.row().state, ReviewState::Reviewing, "{:?}", self.row());
        self.serve(); // started
        self.serve(); // collected: the death
    }
    /// The wait's not-before time is moved into the past, as a note on the waiting row.
    fn time_passes(&self) {
        assert!(
            self.store()
                .move_review(
                    ID,
                    ReviewState::Waiting,
                    ReviewState::Waiting,
                    &Move::new("test", "time passes").set("deadline_ms", 1u64),
                    gate::now_ms(),
                )
                .unwrap()
        );
    }
    fn raised(&self, code: &str) -> Vec<String> {
        let mut all: Vec<String> = self
            .raised
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, _)| c == code)
            .map(|(_, d)| d.clone())
            .collect();
        all.extend(self.door.warnings(code));
        all
    }
}

/// A reviewer that died of its model's usage limit spends NO attempt: the row waits, says which
/// model and until when, and keeps naming the child whose limit it waits for.
#[test]
fn a_reviewer_limited_by_its_model_spends_no_attempt() {
    let reset = gate::now_ms() + 3_600_000;
    let w = World::new("no-attempt", &[Next::Limited], reset);
    w.one_limited_reviewer();
    let r = w.row();
    assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
    assert_eq!(
        r.attempts, 0,
        "a provider's clock is not an attempt: {:?}",
        r.failure
    );
    assert!(
        r.failure.starts_with(WAITING_FOR_LIMIT),
        "the clause the claim reads: {:?}",
        r.failure
    );
    // The sentence names the model and its reset, so a reader knows what is being waited for.
    assert!(r.failure.contains(MODEL), "{}", r.failure);
    assert!(r.failure.contains("UTC"), "{}", r.failure);
    // Held to the reset, and still naming the child whose row the wait was read from.
    assert_eq!(r.deadline_ms, Some(reset));
    assert_eq!(r.reviewer.as_deref(), Some(format!("{HOST}-sub1").as_str()));
    assert_eq!(w.raised("queue_reviewer_limited").len(), 1);
    // And the wait holds: a pass that comes round before the reset claims nobody and starts
    // nothing - a reviewer that would only die again.
    let started = w.placer.started();
    w.queue_pass();
    assert_eq!(w.row().state, ReviewState::Waiting);
    assert_eq!(w.placer.started(), started);
}

/// The reset a provider named is a claim. When the door's own usage endpoint says the model has
/// room, the review is claimed again BEFORE that instant, still with no attempt spent.
#[test]
fn a_limit_that_lifts_early_is_claimed_before_its_reset() {
    let reset = gate::now_ms() + 3_600_000;
    let w = World::new("early", &[Next::Limited, Next::Runs], reset);
    w.one_limited_reviewer();
    assert_eq!(w.row().state, ReviewState::Waiting);
    // The door answers: room. Two passes - one to lift the hold, one to claim - and the row is
    // being reviewed again an hour before the provider said it would.
    w.door.gives_room(MODEL);
    w.queue_pass();
    w.queue_pass();
    let r = w.row();
    assert_eq!(r.state, ReviewState::Reviewing, "{r:?}");
    assert_eq!(r.attempts, 0);
    assert!(
        r.deadline_ms.is_some_and(|d| d != reset),
        "the wait's hold is off the row; what is on it is the claim's own reviewer deadline: \
         {:?}",
        r.deadline_ms
    );
    assert!(
        !model_limit::is_a_limit_wait(&r),
        "the clause went with the hold: {:?}",
        r.failure
    );
    // The history says why it waited and why it started early - the note is on the row.
    let why: Vec<String> = w
        .store()
        .transitions("review", ID)
        .unwrap()
        .into_iter()
        .map(|t| t.why)
        .collect();
    assert!(
        why.iter().any(|t| t.starts_with(WAITING_FOR_LIMIT)),
        "the wait is in the history: {why:?}"
    );
    assert!(
        why.iter().any(|t| t.contains("has lifted")),
        "the lift is in the history: {why:?}"
    );
    w.serve();
    assert_eq!(
        w.placer.started(),
        2,
        "a second reviewer, for a fresh look at the branch"
    );
}

/// `/queue restart` on a row waiting for a model limit starts it at once: the hold comes off, the
/// attempts stay zero, and the row is claimable by the next pass. A `waiting` row that is NOT held
/// is still refused - the verb is for a row that is parked, not for one in line.
#[test]
fn a_person_restarts_a_row_waiting_on_a_limit() {
    let reset = gate::now_ms() + 3_600_000;
    let w = World::new("restart", &[Next::Limited], reset);
    w.one_limited_reviewer();
    let said = verbs::restart_by(&w.store(), ID, "operator:dead", &|_: SessionEvent| {}).unwrap();
    assert!(said.contains("pg"), "{said}");
    let r = w.row();
    assert_eq!(r.state, ReviewState::Waiting);
    assert_eq!(r.attempts, 0);
    assert_eq!(r.deadline_ms, None, "a restart means NOW: {:?}", r);
    assert!(r.failure.is_empty(), "{:?}", r.failure);
    // The next pass claims it, whatever the provider's clock says.
    w.queue_pass();
    assert_eq!(w.row().state, ReviewState::Reviewing);
    // A plain waiting row is in line, not parked: the verb still refuses it.
    let e = verbs::restart_by(&w.store(), ID, "operator:dead", &|_: SessionEvent| {})
        .err()
        .unwrap_or_default();
    assert!(e.contains("not parked"), "{e}");
}

/// A row waiting on a CLAUDE reviewer's limit is held to the instant its own run named, and the
/// pass that lifts a letibot limit must not strip it: that lift asks the reviewer's session row,
/// and a `claude-…` handle has none, so it would answer "nothing in force" at once. The hold comes
/// off when the instant passes, with no attempt spent either way.
#[test]
fn a_claude_wait_holds_until_the_instant_its_run_named() {
    let reset = gate::now_ms() + 3_600_000;
    let w = World::new("claude-hold", &[Next::Runs], reset);
    // What `Pool::wait_for_claude_limit` writes when a run dies on its window: the clause of its own,
    // the handle it names, and the instant as the row's not-before time.
    let said = notices::claude_limit_wait(
        &w.row(),
        &crate::harness::limit::clock_words_from(gate::now_ms(), reset),
    );
    assert!(
        w.store()
            .move_review(
                ID,
                ReviewState::Waiting,
                ReviewState::Waiting,
                &Move::new("test", said.clone())
                    .set("reviewer", "claude-pg-1")
                    .set("failure", said)
                    .set("deadline_ms", reset),
                gate::now_ms(),
            )
            .unwrap()
    );
    let r = w.row();
    assert!(model_limit::is_a_claude_wait(&r), "{}", r.failure);
    assert!(
        capacity::held_until(&r.failure, r.deadline_ms, gate::now_ms()),
        "held like any wait that spent no attempt"
    );
    // The pass that re-reads every limit wait: this one is left alone, and the row is not claimed.
    w.queue_pass();
    let r = w.row();
    assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
    assert!(
        model_limit::is_a_claude_wait(&r),
        "the session-row lift found nothing and must not strip a process's hold: {}",
        r.failure
    );
    assert_eq!(r.deadline_ms, Some(reset), "its own instant, unchanged");
    assert_eq!(r.attempts, 0);
    // Its instant passes: the hold comes off, and the next pass claims the row.
    w.time_passes();
    w.queue_pass();
    let r = w.row();
    assert!(
        !model_limit::is_a_claude_wait(&r),
        "the hold came off at its own instant: {}",
        r.failure
    );
    assert_eq!(r.attempts, 0, "and no attempt was spent waiting for it");
    w.queue_pass();
    assert_eq!(w.row().state, ReviewState::Reviewing, "{:?}", w.row());
}

/// Three reviews the provider refused do not block a branch nobody has looked at: the wait ends no
/// counted attempt, so the third refusal is the third wait and not a `blocked` row.
#[test]
fn three_refusals_by_the_provider_never_block_the_branch() {
    let reset = gate::now_ms() + 60_000;
    let w = World::new(
        "three",
        &[Next::Limited, Next::Limited, Next::Limited],
        reset,
    );
    for _ in 0..3 {
        w.one_limited_reviewer();
        let r = w.row();
        assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
        assert_eq!(r.attempts, 0);
        w.time_passes();
    }
    let r = w.row();
    assert_eq!(
        r.state,
        ReviewState::Waiting,
        "three refusals, no verdict: {r:?}"
    );
    assert_eq!(r.attempts, 0);
    // Said once per wait, and never the block's raise.
    assert_eq!(w.raised("queue_reviewer_limited").len(), 3);
    assert!(w.raised("queue_blocked").is_empty());
    // `blocked_sentence` reads the history: the waits are passed over, so a later real failure
    // counts as the FIRST attempt rather than the fourth.
    let counted = w
        .store()
        .transitions("review", ID)
        .unwrap()
        .iter()
        .filter(|t| t.why.starts_with(WAITING_FOR_LIMIT))
        .count();
    assert_eq!(counted, 3);
}

/// A reviewer parked on its model's limit says so on the row, holds no attempt, and the row is
/// claimed again only at the provider's reset.
#[test]
fn a_parked_reviewer_says_parked_until_its_reset_and_requeues_there() {
    let reset = gate::now_ms() + 3_600_000;
    let w = World::new("parked-reset", &[Next::Limited, Next::Runs], reset);
    w.one_limited_reviewer();
    let r = w.row();
    assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
    assert_eq!(r.attempts, 0, "{:?}", r.failure);
    assert!(
        r.failure.contains("parked on a limit until"),
        "the row says why it waits: {}",
        r.failure
    );
    assert!(r.failure.contains("UTC"), "{}", r.failure);
    assert_eq!(r.deadline_ms, Some(reset), "held to the provider's reset");
    assert!(
        capacity::held_until(&r.failure, r.deadline_ms, gate::now_ms()),
        "a parked reviewer is not claimed before its reset"
    );
    w.time_passes();
    w.queue_pass();
    assert_eq!(w.row().state, ReviewState::Reviewing, "{:?}", w.row());
}

/// A quota-class provider loss is not a failed review attempt: three of them never block the
/// branch and none is counted.
#[test]
fn a_quota_class_loss_never_counts_toward_the_block() {
    let reset = gate::now_ms() + 60_000;
    let w = World::new("quota", &[Next::Quota, Next::Quota, Next::Quota], reset);
    for _ in 0..3 {
        w.queue_pass();
        assert_eq!(w.row().state, ReviewState::Reviewing, "{:?}", w.row());
        w.serve();
        w.serve();
        let r = w.row();
        assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
        assert_eq!(r.attempts, 0, "quota loss counted: {:?}", r.failure);
        assert!(
            r.failure.starts_with(model_limit::WAITING_FOR_QUOTA),
            "{}",
            r.failure
        );
        w.time_passes();
    }
    assert!(w.raised("queue_blocked").is_empty());
}

/// The reviewer is spawned as the gatekeeper seat, the seat that follows a fallback on a limit.
#[test]
fn a_reviewer_is_spawned_as_the_gatekeeper_seat() {
    let w = World::new("switch-spec", &[Next::Runs], gate::now_ms() + 60_000);
    w.queue_pass();
    w.serve();
    let specs = w.placer.specs.lock().unwrap().clone();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].role, "gatekeeper");
}

/// Even if a reviewer's deadline passes while its child is parked, the queue's upkeep records the
/// wait rather than counting an attempt or blocking the branch.
#[test]
fn a_parked_reviewer_is_not_late_and_spends_no_attempt_at_its_deadline() {
    let reset = gate::now_ms() + 3_600_000;
    let w = World::new("parked-deadline", &[Next::Limited], reset);
    w.queue_pass();
    let handle = format!("{HOST}-sub1");
    w.placer.write_the_park(&handle).unwrap();
    assert!(
        w.store()
            .move_review(
                ID,
                ReviewState::Reviewing,
                ReviewState::Reviewing,
                &Move::new("test", "reviewer started")
                    .set("reviewer", handle)
                    .set("deadline_ms", 1u64),
                gate::now_ms(),
            )
            .unwrap()
    );
    w.queue_pass();
    let r = w.row();
    assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
    assert_eq!(r.attempts, 0, "{:?}", r.failure);
    assert!(
        r.failure.contains("parked on a limit until"),
        "{}",
        r.failure
    );
    assert_eq!(r.deadline_ms, Some(reset));
}
