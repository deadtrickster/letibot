//! The queues against real git repositories - every requirement of with a test that would
//! fail on the v23 queue. Temp repositories and temp stores only: no model, no daemon, and never
//! `~/.local/share/letibot/sessions.db`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A test's hook, run with every recorded event.
type EventHook = Arc<dyn Fn(&SessionEvent) + Send + Sync>;

use letibot_sessionlog::SessionEvent;
use letibot_tokencore::store::{
    Approval, HealthState, LeaseClaim, LeaseOutcome, MergePriority, MergeState, Move, NewReview,
    ReviewKind, ReviewState, Store, StoreError,
};
use letibot_tools::builtins::task::{TaskRunner, TaskSpec, TaskStatus};
use letibot_tools::builtins::verdict::ReviewDesk;
use letibot_tools::gatekeeper::{Decision, LookedAt, ReviewRequest, Submission};

use super::*;
use crate::mergequeue::gate::{GateControl, GateRun, GateRunner, GreenGate, LocalGate};
use crate::mergequeue::settings::QueueSettings;
use crate::sessions::gatekeeper::ReviewerPlacement;

// ===== Fixtures =====

/// Wait for the queue's own clock to leave the millisecond `at`. A row stamped in one millisecond
/// is not "before" the next pass when the pass reads the same one, so an ordering by stamp waits
/// here rather than sleeping a number at it.
fn clock_past(at: u64) {
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || gate::now_ms() > at),
        "the queue's clock never left {at}ms"
    );
}

pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "letibot-r61-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(std::fs::canonicalize(&p).unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn sh(dir: &Path, args: &[&str]) -> String {
    let out = letibot_tools::testing::git(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

const GATE_MD: &str = "# agents\n\n## Merge gate\n\n```sh\ntest ! -f broken\n```\n";

/// A project whose gate has two tiers: what a branch must pass to land, and what main's health is
/// judged by afterwards. Two files, so one landing can be red for the full gate alone.
const TWO_TIER_MD: &str = "# agents\n\n## Quick gate\n\n```sh\ntest ! -f quick-broken\n```\n\n\
                          ## Full gate\n\n```sh\ntest ! -f full-broken\n```\n";

/// A repository with a gate: `main` carries `AGENTS.md` whose gate is red while a file named
/// `broken` exists - so a test turns the target red with one commit.
pub(crate) fn repo(under: &Path) -> PathBuf {
    repo_with(under, GATE_MD)
}

/// [`repo`], with the `AGENTS.md` the caller named.
pub(crate) fn repo_with(under: &Path, md: &str) -> PathBuf {
    let repo = under.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    // The landing rebases into this repository with the daemon's environment, so the identity and
    // the signing policy have to be the repository's own rather than the box's.
    letibot_tools::testing::repo_config(&repo);
    std::fs::write(repo.join("AGENTS.md"), md).unwrap();
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    sh(&repo, &["add", "."]);
    sh(&repo, &["commit", "-q", "-m", "base"]);
    std::fs::canonicalize(repo).unwrap()
}

pub(crate) fn commit(dir: &Path, file: &str, text: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    sh(dir, &["add", "-A"]);
    sh(dir, &["commit", "-q", "-m", msg]);
    sh(dir, &["rev-parse", "HEAD"])
}

/// A branch in a worktree of its own (what `task_start` makes), with one commit on it.
pub(crate) fn branch(repo: &Path, name: &str, file: &str) -> (PathBuf, String, String) {
    let wt = repo.parent().unwrap().join(format!("wt-{name}"));
    let base = sh(repo, &["rev-parse", "main"]);
    sh(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &format!("agent/{name}"),
            &wt.to_string_lossy(),
            "main",
        ],
    );
    let head = commit(&wt, file, &format!("{name}\n"), &format!("work on {name}"));
    (wt, base, head)
}

#[derive(Default)]
pub(crate) struct Door {
    pub(crate) events: Mutex<Vec<SessionEvent>>,
    pub(crate) rung: Mutex<usize>,
    pub(crate) projects: Mutex<Vec<String>>,
    pub(crate) repositories: Mutex<Vec<String>>,
    /// `(repository, code)` of every warning published for one repository only.
    pub(crate) scoped: Mutex<Vec<(String, String)>>,
    /// The sessions [`QueueDoor::session_live`] answers `true` for.
    pub(crate) live: Mutex<Vec<String>>,
    /// `(repository, text)` of every message this door put on a session.
    pub(crate) delivered: Mutex<Vec<(String, String)>>,
    /// `(session, text)` of every message it put on ONE session - the verdict a session asked
    /// for (`QueueDoor::deliver_session`).
    pub(crate) told: Mutex<Vec<(String, String)>>,
    /// Whether [`QueueDoor::delivers`] answers true - off by default, so every existing test keeps
    /// the card-only path exactly.
    pub(crate) delivers: Mutex<bool>,
    /// Run with every event after it is recorded: the only code that runs between two attempts of
    /// a retrying worker, so it is where a test makes the world change while it waits.
    pub(crate) hook: Mutex<Option<EventHook>>,
    /// What [`QueueDoor::repository_roots`] answers: the project's live root sessions.
    pub(crate) roots: Mutex<Vec<String>>,
    /// The models [`QueueDoor::limit_has_room`] answers `true` for - a usage limit that has lifted.
    pub(crate) room: Mutex<Vec<String>>,
}

impl QueueDoor for Door {
    fn announce(&self, event: SessionEvent) {
        if let Some(f) = self.hook.lock().unwrap().clone() {
            f(&event);
        }
        self.events.lock().unwrap().push(event);
    }
    fn announce_to(&self, repository: &str, event: SessionEvent) {
        if let SessionEvent::Warning { code, .. } = &event {
            self.scoped
                .lock()
                .unwrap()
                .push((repository.to_string(), code.clone()));
        }
        self.events.lock().unwrap().push(event);
    }
    fn ring_reviewers(&self) {
        *self.rung.lock().unwrap() += 1;
    }
    fn ring_project(&self, session_id: &str) -> Result<String, String> {
        self.projects.lock().unwrap().push(session_id.into());
        Ok(format!("rang {session_id}"))
    }
    fn ring_repository(&self, repository: &str) -> Result<String, String> {
        self.repositories.lock().unwrap().push(repository.into());
        Ok(format!("rang the roots of {repository}"))
    }
    fn delivers(&self) -> bool {
        *self.delivers.lock().unwrap()
    }
    fn deliver_repository(&self, repository: &str, text: &str) -> Result<String, String> {
        self.delivered
            .lock()
            .unwrap()
            .push((repository.to_string(), text.to_string()));
        Ok(format!("told the roots of {repository}"))
    }
    fn deliver_session(&self, session_id: &str, text: &str) -> Result<String, String> {
        self.told
            .lock()
            .unwrap()
            .push((session_id.to_string(), text.to_string()));
        Ok(format!("`{session_id}` was told"))
    }
    fn session_live(&self, session_id: &str) -> bool {
        self.live.lock().unwrap().iter().any(|s| s == session_id)
    }
    fn repository_roots(&self, _repository: &str) -> Vec<String> {
        self.roots.lock().unwrap().clone()
    }
    /// This door has a list of live sessions, so a reviewer absent from it is a reviewer gone.
    fn sees_sessions(&self) -> bool {
        true
    }
    fn limit_has_room(&self, model: &str) -> bool {
        self.room.lock().unwrap().iter().any(|m| m == model)
    }
}

impl Door {
    /// Say that a model's door has room again, as its usage endpoint would answer.
    pub(crate) fn gives_room(&self, model: &str) {
        self.room.lock().unwrap().push(model.to_string());
    }

    pub(crate) fn warnings(&self, code: &str) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Warning {
                    code: c, detail, ..
                } if c == code => Some(detail.clone()),
                _ => None,
            })
            .collect()
    }
}

pub(crate) fn me(tag: &str) -> LeaseClaim {
    LeaseClaim {
        owner: format!("test/{tag}"),
        pid: std::process::id(),
        host: "test".into(),
        build: "test".into(),
    }
}

/// The tests' landing root: beside the repository, inside the test's own temporary directory
/// so a test never writes into the box's real `~/.local/share/letibot/landing`.
pub(crate) fn test_landing_root() -> crate::mergequeue::serve::LandingRootFor {
    Arc::new(|repo: &Path| {
        Ok(repo
            .parent()
            .map(|p| p.join("landing"))
            .unwrap_or_else(|| repo.join("landing")))
    })
}

pub(crate) fn env(gate: Arc<dyn GateRunner>, door: Arc<Door>, who: &str) -> Arc<QueueEnv> {
    env_with(gate, door, who, QueueSettings::default())
}

pub(crate) fn env_with(
    gate: Arc<dyn GateRunner>,
    door: Arc<Door>,
    who: &str,
    settings: QueueSettings,
) -> Arc<QueueEnv> {
    env_with_desk(gate, door, who, settings, None)
}

/// [`env_with`], with the review desk the worker asks about a reviewer that is no longer alive -
/// `None` for a queue whose daemon has no desk to ask (every test that starts no reviewer).
pub(crate) fn env_with_desk(
    gate: Arc<dyn GateRunner>,
    door: Arc<Door>,
    who: &str,
    settings: QueueSettings,
    desk: Option<Arc<letibot_tools::builtins::verdict::ReviewDesk>>,
) -> Arc<QueueEnv> {
    env_with_desk_and_hosts(
        gate,
        door,
        who,
        settings,
        desk,
        crate::mergequeue::review::hosts::ReviewHosts::new(),
        Some(vec!["local".to_string()]),
    )
}

/// Both, for a test that needs a desk to ask AND a pool whose facts it installed.
fn env_with_desk_and_hosts(
    gate: Arc<dyn GateRunner>,
    door: Arc<Door>,
    who: &str,
    settings: QueueSettings,
    desk: Option<Arc<letibot_tools::builtins::verdict::ReviewDesk>>,
    hosts: Arc<crate::mergequeue::review::hosts::ReviewHosts>,
    reviewer_hosts: Option<Vec<String>>,
) -> Arc<QueueEnv> {
    Arc::new(QueueEnv {
        me: me(who),
        gate,
        door,
        desk,
        settings: Arc::new(move |_| Ok(settings.clone())),
        landing_root: test_landing_root(),
        gate_deadline: Duration::from_secs(60),
        gate_setup_deadline: gate::GATE_SETUP_DEADLINE,
        gate_lock: None,
        review_deadline_ms: REVIEW_DEADLINE_MS,
        reviewer_start_grace_ms: REVIEWER_START_GRACE_MS,
        reviewers_at_once: None,
        hosts,
        reviewer_hosts,
        idle: Duration::from_millis(50),
        claude: None,
    })
}

struct World {
    dir: TempDir,
    repo: PathBuf,
    db: PathBuf,
    door: Arc<Door>,
}

impl World {
    fn new(tag: &str) -> Self {
        World::with_agents(tag, GATE_MD)
    }

    /// A world whose repository declares `md` as its gate - a two-tier one, or one with no gate.
    fn with_agents(tag: &str, md: &str) -> Self {
        let dir = TempDir::new(tag);
        let repo = repo_with(&dir.0, md);
        let db = dir.0.join("sessions.db");
        World {
            repo,
            db,
            dir,
            door: Arc::new(Door::default()),
        }
    }
    fn store(&self) -> Store {
        Store::open(&self.db).unwrap()
    }
    fn key(&self) -> String {
        self.repo.display().to_string()
    }
    /// A worker that holds the lease, as the supervisor would hand it one.
    fn worker(&self, gate: Arc<dyn GateRunner>, who: &str) -> RepoQueue {
        self.worker_with(gate, who, QueueSettings::default())
    }
    /// A worker for a test that pins the project's automatic target gating: the opt-in is on.
    fn auto_worker(&self, gate: Arc<dyn GateRunner>, who: &str) -> RepoQueue {
        self.worker_with(gate, who, auto_gate())
    }
    fn worker_with(
        &self,
        gate: Arc<dyn GateRunner>,
        who: &str,
        settings: QueueSettings,
    ) -> RepoQueue {
        self.worker_holding(gate, who, settings, None)
    }
    /// [`World::worker_with`], with a review desk the worker can ask - see
    /// [`QueueEnv::desk`].
    fn worker_holding(
        &self,
        gate: Arc<dyn GateRunner>,
        who: &str,
        settings: QueueSettings,
        desk: Option<Arc<letibot_tools::builtins::verdict::ReviewDesk>>,
    ) -> RepoQueue {
        self.worker_in_and_holding(
            gate,
            who,
            settings,
            desk,
            crate::mergequeue::review::hosts::ReviewHosts::new(),
            Some(vec!["local".to_string()]),
        )
    }
    /// The same worker, in a pool whose facts and machines the caller named.
    fn worker_in(
        &self,
        gate: Arc<dyn GateRunner>,
        who: &str,
        settings: QueueSettings,
        hosts: Arc<crate::mergequeue::review::hosts::ReviewHosts>,
        reviewer_hosts: Option<Vec<String>>,
    ) -> RepoQueue {
        self.worker_in_and_holding(gate, who, settings, None, hosts, reviewer_hosts)
    }
    /// Both, for a test that needs a desk to ask AND a pool whose facts it installed.
    fn worker_in_and_holding(
        &self,
        gate: Arc<dyn GateRunner>,
        who: &str,
        settings: QueueSettings,
        desk: Option<Arc<letibot_tools::builtins::verdict::ReviewDesk>>,
        hosts: Arc<crate::mergequeue::review::hosts::ReviewHosts>,
        reviewer_hosts: Option<Vec<String>>,
    ) -> RepoQueue {
        let env = env_with_desk_and_hosts(
            gate,
            self.door.clone(),
            who,
            settings,
            desk,
            hosts,
            reviewer_hosts,
        );
        let store = self.store();
        assert!(matches!(
            store
                .acquire_queue_lease(&self.key(), &env.me, gate::now_ms(), LEASE_TTL_MS)
                .unwrap(),
            LeaseOutcome::Held { .. }
        ));
        // A process table of the test's own: a container runtime or a reviewer's `sleep` on the
        // box must not decide whether a fixture's tree is in use.
        RepoQueue::new(store, self.repo.clone(), env).with_proc_root(self.proc_root())
    }
    /// The fixture's `/proc`: empty unless a test puts a process in it.
    fn proc_root(&self) -> PathBuf {
        let proc = self.dir.0.join("proc");
        let _ = std::fs::create_dir_all(&proc);
        proc
    }
    fn enqueue(&self, name: &str, wt: &Path, base: &str, head: &str) {
        self.store()
            .enqueue_review(
                &NewReview {
                    id: name.into(),
                    repository: self.key(),
                    target: "main".into(),
                    kind: ReviewKind::Branch,
                    session_id: format!("s-{name}"),
                    branch: format!("agent/{name}"),
                    worktree: Some(wt.display().to_string()),
                    base_sha: base.into(),
                    head_sha: head.into(),
                    brief: format!("do {name}"),
                    priority: MergePriority::Subagent,
                    fixes: None,
                    evidence: "enqueued".into(),
                },
                "test",
                gate::now_ms(),
            )
            .unwrap();
    }
    /// The reviewer's accept, as the review pool writes it - bound to the head the claim read.
    fn accept(&self, id: &str, owner: &str) -> String {
        let s = self.store();
        let r = s.review_row(id).unwrap().unwrap();
        assert_eq!(r.state, ReviewState::Reviewing, "{r:?}");
        // Unique per approval, as the review pool's is: a branch sent back to review is approved
        // again under a new merge row.
        let merge_id = match s.merge_row(&format!("m-{id}")).unwrap() {
            None => format!("m-{id}"),
            Some(_) => format!("m-{id}-{}", gate::now_ms()),
        };
        assert!(
            s.approve_review(
                id,
                &Approval {
                    expect: ReviewState::Reviewing,
                    expect_owner: Some(owner.into()),
                    reviewed_sha: r.head_sha.clone(),
                    reviewed_base: String::new(),
                    by: "reviewer:sub-1".into(),
                    reasons: vec!["fine".into()],
                    files: vec![],
                    commands: vec![],
                    why: "accepted".into(),
                    merge_id: merge_id.clone(),
                },
                gate::now_ms(),
            )
            .unwrap()
        );
        merge_id
    }
    fn tip(&self) -> String {
        sh(&self.repo, &["rev-parse", "main"])
    }
}

/// A process in the fixture's table, sitting in `tree`: the three files the in-use rules read. No
/// real process exists, so the test says what a `sleep` cwd'd there would mean without one.
fn a_process_in(world: &World, tree: &Path, comm: &str) -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(4_200);
    let pid = NEXT.fetch_add(1, Ordering::Relaxed);
    let entry = world.proc_root().join(pid.to_string());
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("comm"), format!("{comm}\n")).unwrap();
    std::fs::write(entry.join("stat"), format!("{pid} ({comm}) S 1 0 0 0\n")).unwrap();
    std::os::unix::fs::symlink(tree, entry.join("cwd")).unwrap();
    pid
}

/// And its exit: the entry a zombie leaves, which every rule here reads as gone.
fn a_process_gone(world: &World, pid: u32) {
    let _ = std::fs::remove_dir_all(world.proc_root().join(pid.to_string()));
}

fn run(q: &RepoQueue, passes: usize) {
    let stop = AtomicBool::new(false);
    for _ in 0..passes {
        assert_ne!(q.settle(&stop).unwrap(), Pass::LostLease);
    }
}

/// A daemon taking the queue, as `serve.rs` asks it - at an instant the caller names and under the
/// project's `[queue]`, so a test can walk hours of lease takes without sleeping through them.
fn at_start(w: &World, settings: &QueueSettings, now: u64) -> crate::mergequeue::verbs::AtStart {
    crate::mergequeue::verbs::regate_at_start(&w.store(), &w.key(), "test/a", settings, now)
        .unwrap()
}

/// The project settings for a test that pins the automatic target gate: the opt-in is on.
fn auto_gate() -> QueueSettings {
    QueueSettings {
        auto_gate: true,
        ..QueueSettings::default()
    }
}

// ===== How many reviewers at once =====

/// The claim limit belongs to the placement: the project's `reviewers_at_once` is honoured, a `vm`
/// queue keeps the VM-slot count, a `host` queue on this machine alone claims the old fixed number,
/// and with `reviewer_hosts` set it claims what the declared hosts can take.
#[test]
fn a_host_queue_claims_its_own_number_of_reviews_and_a_vm_queue_keeps_the_vm_slots() {
    use crate::mergequeue::settings::Reviewers;
    let w = World::new("reviewers-at-once");
    // Five branches, each with a worktree of its own, all waiting for a reviewer.
    for i in 0..5 {
        let name = format!("b{i}");
        let (wt, base, head) = branch(&w.repo, &name, &format!("{name}.txt"));
        w.enqueue(&name, &wt, &base, &head);
    }
    // A function and not a closure: a closure here captured the FIRST world, and the shadowed
    // `w` below is a different binding - it counted another repository's rows and answered zero.
    fn reviewing(w: &World) -> usize {
        w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .into_iter()
            .filter(|r| r.state == ReviewState::Reviewing)
            .count()
    }

    // A number the project named - three, on a queue that would otherwise take four here.
    let q = w.worker_with(
        Arc::new(GreenGate),
        "at-once",
        QueueSettings {
            reviewers: Reviewers::Host,
            reviewers_at_once: Some(3),
            ..Default::default()
        },
    );
    run(&q, 1);
    assert_eq!(reviewing(&w), 3, "three claimed, and two still in line");

    // And `vm` ignores that number, because a VM reviewer's limit is the box's firecode taps.
    let w = World::new("reviewers-at-once-vm");
    for i in 0..5 {
        let name = format!("b{i}");
        let (wt, base, head) = branch(&w.repo, &name, &format!("{name}.txt"));
        w.enqueue(&name, &wt, &base, &head);
    }
    let q = w.worker_with(
        Arc::new(GreenGate),
        "at-once-vm",
        QueueSettings {
            reviewers: Reviewers::Vm,
            reviewers_at_once: Some(4),
            ..Default::default()
        },
    );
    run(&q, 1);
    assert_eq!(
        reviewing(&w),
        crate::mergequeue::serve::MAX_REVIEWING,
        "a `vm` queue claims exactly what it always did"
    );

    // A `host` queue on the default pool (this machine alone) claims the old fixed number,
    // whatever the box's cores: reviewers stay here, unchanged.
    let w = World::new("reviewers-at-once-default");
    for i in 0..5 {
        let name = format!("b{i}");
        let (wt, base, head) = branch(&w.repo, &name, &format!("{name}.txt"));
        w.enqueue(&name, &wt, &base, &head);
    }
    let hosts = crate::mergequeue::review::hosts::ReviewHosts::new();
    hosts.set_spare(None, Some(16.0), None);
    let q = w.worker_in(
        Arc::new(GreenGate),
        "at-once-default",
        QueueSettings::default(),
        hosts,
        Some(vec!["local".to_string()]),
    );
    run(&q, 1);
    assert_eq!(
        reviewing(&w),
        crate::mergequeue::serve::MAX_REVIEWING,
        "this machine alone claims what a queue always did"
    );

    // With `reviewer_hosts` set, the claim is what the declared hosts and this machine can take:
    // two machines of four places each, so all five rows are claimed.
    let _file = crate::mergequeue::review::hosts::tests::HostsFile::with(&["lab2x1"]);
    let w = World::new("reviewers-at-once-fan-out");
    for i in 0..5 {
        let name = format!("b{i}");
        let (wt, base, head) = branch(&w.repo, &name, &format!("{name}.txt"));
        w.enqueue(&name, &wt, &base, &head);
    }
    let hosts = crate::mergequeue::review::hosts::ReviewHosts::new();
    hosts.set_spare(None, Some(16.0), None);
    hosts.set_spare(Some("lab2x1"), Some(16.0), None);
    let q = w.worker_in(
        Arc::new(GreenGate),
        "at-once-fan-out",
        QueueSettings::default(),
        hosts,
        Some(vec!["lab2x1".to_string(), "local".to_string()]),
    );
    run(&q, 1);
    assert_eq!(
        reviewing(&w),
        5,
        "more than one machine's four places: the reviewers fan out"
    );
}

// ===== The landing =====

/// A landing taken out of line while its gate runs does not land - the safety half of *`rm` on a
/// `gating` row*: the person's verb moves the row to `withdrawn`, the gate finishes afterwards saying
/// *passed*, and neither may undo the person's word or move `main`.
#[test]
fn a_landing_withdrawn_while_its_gate_runs_does_not_land() {
    /// A gate that waits until the test lets it go, so the row can be withdrawn WHILE it runs.
    /// Only the LANDING's gate is held, and the wait has a deadline, so a test that fails
    /// before it lets go cannot wedge the whole binary.
    struct HeldGate {
        go: Arc<(Mutex<bool>, std::sync::Condvar)>,
    }
    impl GateRunner for HeldGate {
        fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
            if !wt.join("held.txt").exists() {
                return GreenGate.run(wt, steps, ctl);
            }
            let (lock, cv) = &*self.go;
            let mut open = lock.lock().unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(30);
            while !*open {
                let left = until.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                open = cv.wait_timeout(open, left).unwrap().0;
            }
            drop(open);
            GreenGate.run(wt, steps, ctl)
        }
        fn name(&self) -> String {
            "held (test)".into()
        }
    }
    let w = World::new("withdraw-gating");
    let (wt, base, head) = branch(&w.repo, "held", "held.txt");
    w.enqueue("held", &wt, &base, &head);
    let go = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let q = w.worker(Arc::new(HeldGate { go: go.clone() }), "a");
    let stop = AtomicBool::new(false);
    // Passes, not `settle` - a pass starts a gate and goes on; `settle` waits for a gate in
    // flight to end, and this one is held until the row has been withdrawn. The target is gated
    // first (its own health), so it takes a few passes to reach the landing.
    assert_ne!(q.pass(&stop).unwrap(), Pass::LostLease);
    let m = w.accept("held", "test/a");
    let mut gating = false;
    for _ in 0..12 {
        assert_ne!(q.pass(&stop).unwrap(), Pass::LostLease);
        if w.store().merge_row(&m).unwrap().unwrap().state == MergeState::Gating {
            gating = true;
            break;
        }
    }
    assert!(gating, "the premise: the landing's gate is running");
    let before = w.tip();
    // The person takes it out of line - the verb the pane offers on a `gating` row.
    let said = crate::mergequeue::verbs::remove(&w.store(), &m, "operator", &|_| {})
        .expect("a gating landing can be withdrawn");
    assert!(said.contains("withdrawn"), "{said}");
    // …and the gate finishes, having passed.
    *go.0.lock().unwrap() = true;
    go.1.notify_all();
    run(&q, 3);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(
        row.state,
        MergeState::Withdrawn,
        "a verdict does not undo the person's word: {row:?}"
    );
    assert_eq!(w.tip(), before, "and nothing landed on main");
    assert!(
        !w.repo.join("held.txt").exists(),
        "the branch's work is not in the target's tree"
    );
}

/// The whole path: claimed for review, approved bound to its head, rebased onto the target's
/// tip in the dedicated worktree, gated, landed by compare-and-swap, the operator's checkout
/// brought along, the branch and its worktree retired - and every move in the history.
#[test]
fn an_approved_branch_lands_through_the_gate_in_the_queues_own_worktree() {
    let w = World::new("land");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    // main moves after the branch was cut, so the landing is a real rebase.
    let moved = commit(&w.repo, "a.txt", "two\n", "main moves");
    w.enqueue("one", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");

    run(&q, 1);
    let r = w.store().review_row("one").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Reviewing, "claimed: {r:?}");
    assert_eq!(r.owner, "test/a");
    assert_eq!(r.head_sha, head, "the claim binds the head it read");
    assert!(
        *w.door.rung.lock().unwrap() >= 1,
        "the reviewers' session was rung"
    );

    let m = w.accept("one", "test/a");
    run(&q, 2);
    let landed = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(landed.state, MergeState::Landed, "{landed:?}");
    let tip = w.tip();
    assert_eq!(landed.landed_sha.as_deref(), Some(tip.as_str()));
    assert_eq!(
        sh(&w.repo, &["rev-parse", "HEAD~1"]),
        moved,
        "rebased onto the tip main had, not merged over a stale base"
    );
    assert_eq!(
        sh(&w.repo, &["status", "--porcelain"]),
        "",
        "the operator's checkout of main followed the landing — its index is not the old tree"
    );
    assert!(
        w.repo.join("one.txt").exists(),
        "and its working tree has the work"
    );
    assert!(
        landed
            .gate_steps
            .iter()
            .any(|s| s.command == "test ! -f broken"),
        "the gate is the target's own: {:?}",
        landed.gate_steps
    );
    assert!(
        !wt.exists(),
        "the branch's own worktree is retired after the landing"
    );
    assert!(
        crate::mergequeue::git::branch_head(&w.repo, "agent/one").is_none(),
        "and the branch"
    );
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.state, HealthState::Green);
    assert_eq!(health.sha, tip, "the gate passed on exactly this tree");
    let history: Vec<String> = w
        .store()
        .transitions("merge", &m)
        .unwrap()
        .into_iter()
        .map(|t| t.to_state)
        .collect();
    assert_eq!(history, vec!["queued", "gating", "gating", "landed"]);
    assert!(
        !crate::mergequeue::git::checkouts_of(&w.repo, "main").is_empty(),
        "the landing never checked anything out in the operator's place"
    );
    // The operator: "the merges and branches shoudlnt land into.git".
    assert!(
        !w.repo.join(".git").join(git::OLD_LANDING_NAME).exists(),
        "nothing landed inside .git"
    );
    assert!(
        git::landing_dir_in(&w.dir.0.join("landing"), &w.repo)
            .join("one.txt")
            .exists(),
        "the landing tree is the queue's own, outside .git, at the landed tip"
    );
}

/// A gate whose NAME is a host's, which is the whole of what a row carries about where it ran. The
/// transport is `gate_host`'s and needs the operator's fleet key, so what a test can hold is that
/// the name reaches the rows a person reads.
struct OnHost(&'static str);

impl GateRunner for OnHost {
    fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        LocalGate.run(wt, steps, ctl)
    }
    fn name(&self) -> String {
        self.0.to_string()
    }
}

/// The done-when's readable half: a landing, and every row it leaves behind says on which machine
/// its gate ran - the merge row a person reads last, the transition that ran it, and the target's
/// health. Silent about the host is how a gate on lubuntu1 and a gate on this box read alike.
#[test]
fn a_landing_names_the_machine_its_gate_ran_on() {
    let w = World::new("host-gate-said");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q = w.worker(Arc::new(OnHost("lubuntu1")), "a");
    run(&q, 1);
    let m = w.accept("one", "test/a");
    run(&q, 2);

    let landed = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(landed.state, MergeState::Landed, "{landed:?}");
    assert!(
        landed.evidence.contains(", lubuntu1 gate)"),
        "the landed row says where its gate ran: {}",
        landed.evidence
    );
    // And the row the gate's own line was written to, while it ran: one step, on that machine.
    let said: Vec<String> = w
        .store()
        .transitions("merge", &m)
        .unwrap()
        .into_iter()
        .map(|t| t.why)
        .collect();
    assert!(
        said.iter()
            .any(|why| why.contains("(1 step(s), lubuntu1 gate)")),
        "a pane reading the queue mid-gate is told the machine: {said:?}"
    );
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.state, HealthState::Green);
    assert!(
        health.evidence.contains(", lubuntu1 gate)"),
        "and the green tip says which machine judged it: {}",
        health.evidence
    );
}

/// The target moved during the gate → rebase and gate again, not fail (requirement 3). The
/// v23 queue's `merge --ff-only` failed and parked the entry `failed`.
#[test]
fn a_target_that_moves_during_the_gate_is_rebased_onto_and_gated_again() {
    /// A gate that, the first time it runs on a branch, lets somebody commit to main by hand.
    struct HandCommitDuringGate {
        repo: PathBuf,
        done: Mutex<bool>,
    }
    impl GateRunner for HandCommitDuringGate {
        fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
            let on_branch = wt.join("x.txt").exists();
            let mut done = self.done.lock().unwrap();
            if on_branch && !*done {
                *done = true;
                commit(&self.repo, "hand.txt", "by hand\n", "a hand commit");
            }
            GreenGate.run(wt, steps, ctl)
        }
    }
    let w = World::new("moved-target");
    let (wt, base, head) = branch(&w.repo, "x", "x.txt");
    w.enqueue("x", &wt, &base, &head);
    let q = w.worker(
        Arc::new(HandCommitDuringGate {
            repo: w.repo.clone(),
            done: Mutex::new(false),
        }),
        "a",
    );
    run(&q, 1);
    let m = w.accept("x", "test/a");
    run(&q, 1);
    // The gates run on their own thread, so the pass that applies the moved target's verdict
    // goes straight on to gate the new tip and land again: the move back in line is read off
    // the history.
    let back: Vec<_> = w
        .store()
        .transitions("merge", &m)
        .unwrap()
        .into_iter()
        .filter(|t| t.from_state.as_deref() == Some("gating") && t.to_state != "gating")
        .collect();
    assert_eq!(
        back.first().map(|t| t.to_state.as_str()),
        Some("queued"),
        "back in line, not failed: {back:?}"
    );
    assert!(
        back[0].why.contains("moved during the gate"),
        "{}",
        back[0].why
    );
    run(&q, 3);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert!(w.repo.join("hand.txt").exists() && w.repo.join("x.txt").exists());
    assert_eq!(
        sh(&w.repo, &["log", "--format=%s", "-3", "main"]),
        "work on x\na hand commit\nbase",
        "the hand commit is kept and the branch is on top of it"
    );
}

/// The verdict is bound to the head it judged: a branch that moved
/// after approval goes back to review; a rebase onto a newer main is not a move.
#[test]
fn a_branch_that_moves_after_approval_goes_back_to_review_and_a_rebase_does_not() {
    let w = World::new("bound");
    let (wt, base, head) = branch(&w.repo, "b", "b.txt");
    w.enqueue("b", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("b", "test/a");
    // A commit after the approval: the change is not the one judged.
    let newer = commit(&wt, "b2.txt", "more\n", "unreviewed");
    run(&q, 1);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Moved, "{row:?}");
    let r = w.store().review_row("b").unwrap().unwrap();
    assert!(
        matches!(r.state, ReviewState::Waiting | ReviewState::Reviewing),
        "back in review: {r:?}"
    );
    assert_eq!(r.head_sha, newer, "with the new head");
    assert_eq!(w.tip(), base, "and nothing landed");

    // Now a branch rebased onto a newer main, same change: it lands.
    let (wt2, base2, head2) = branch(&w.repo, "c", "c.txt");
    w.enqueue("c", &wt2, &base2, &head2);
    // Claim it (the first one still waits for a reviewer and holds one of two slots).
    run(&q, 1);
    let m2 = w.accept("c", "test/a");
    commit(&w.repo, "z.txt", "z\n", "main moves");
    sh(&wt2, &["rebase", "-q", "main"]);
    run(&q, 3);
    let row = w.store().merge_row(&m2).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{}", row.evidence);
}

/// Thirty minutes, then `timed out` - its own outcome, and the gate's whole process group is
/// killed. Here the budget is ten seconds and the step sleeps a minute (R748).
///
/// The budget runs from the step's own command, not from the run: a loaded box's setup (the
/// scratch, the cgroup, the spawn) is bounded by the setup's own bound and takes none of the
/// steps' ten seconds, and the worker's clock and the runner's are armed at the same instant.
/// That is what makes the outcome deterministic under load: the step's pid is written before any
/// deadline can fire, the step is killed by its own deadline, and its row is `timed_out`.
#[test]
fn a_gate_past_its_deadline_is_killed_and_timed_out_is_its_own_outcome() {
    let w = World::new("deadline");
    let pidfile = w.dir.0.join("sleeper.pid");
    std::fs::write(
        w.repo.join("AGENTS.md"),
        format!(
            "## Merge gate\n\n```sh\nsh -c 'echo $$ > {}; exec sleep 60'\n```\n",
            pidfile.display()
        ),
    )
    .unwrap();
    sh(&w.repo, &["commit", "-q", "-am", "a slow gate"]);
    let (wt, base, head) = branch(&w.repo, "slow", "s.txt");
    w.enqueue("slow", &wt, &base, &head);
    let mut e = env(Arc::new(LocalGate), w.door.clone(), "a");
    Arc::get_mut(&mut e).unwrap().gate_deadline = Duration::from_secs(10);
    // Generous, so the setup's own bound cannot fire here: what this proves is that the steps'
    // budget starts at the step and that the setup has no share of it.
    Arc::get_mut(&mut e).unwrap().gate_setup_deadline = Duration::from_secs(60);
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    let started = std::time::Instant::now();
    run(&q, 1);
    let ended_at = std::time::SystemTime::now();
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::TimedOut, "{h:?}");
    assert!(
        h.gate_steps
            .iter()
            .any(|s| s.outcome == letibot_tokencore::store::MergeGateOutcome::TimedOut),
        "the step that ran out of time carries its own outcome: {:?}",
        h.gate_steps
    );
    // The step's first line writes this, so its mtime is the step's own start. From it to the
    // run's end is the budget and no more: a setup that ate the budget would have the step
    // killed before it wrote this, or killed early by the worker's clock.
    let wrote = std::fs::metadata(&pidfile)
        .and_then(|m| m.modified())
        .expect("the step started and wrote its pid before its own deadline");
    let pid: i32 = std::fs::read_to_string(&pidfile)
        .expect("the step's pid")
        .trim()
        .parse()
        .unwrap();
    let ran = ended_at
        .duration_since(wrote)
        .expect("the step started before the run ended");
    assert!(
        ran >= Duration::from_secs(8) && ran < Duration::from_secs(15),
        "the step's deadline ran from the step's command, not from the run: {ran:?}"
    );
    // And the run itself ended inside its bounds - the setup's own plus the budget - never hung.
    assert!(
        started.elapsed() < Duration::from_secs(70),
        "the deadline was kept"
    );
    // SAFETY: signal 0 only asks whether the pid exists.
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    assert!(!alive, "the step's process was killed with its group");
    // And nothing lands on a target nobody could judge.
    run(&q, 1);
    assert_eq!(w.tip(), sh(&w.repo, &["rev-parse", "HEAD"]));
    // And it was said, on this repository's hubs, once.
    let said = w.door.warnings("target_timed_out");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("TIMED OUT"), "{}", said[0]);
    assert!(
        w.door
            .scoped
            .lock()
            .unwrap()
            .iter()
            .any(|(r, c)| r == &w.key() && c == "target_timed_out")
    );
}

/// R748's arithmetic, on made-up instants: which of a run's two bounds the worker's clock has
/// passed. The worker's clock must never fire before the runner's, and the setup must take none
/// of the steps' budget - the two failures that made the deadline test flaky under load.
#[test]
fn the_workers_clock_is_the_steps_budget_from_the_step_and_the_setups_own_before_it() {
    let setup = Duration::from_secs(600);
    let budget = Duration::from_secs(1800);
    // A gate waiting for the box's lock has taken nothing up: the wait is the box's, nobody's
    // deadline - however long it has been since the pass that published the run.
    assert_eq!(late_at(9_000_000, 0, 0, setup, budget), Late::No);
    // The thread took the run up at 1_000_000: the setup may take its whole bound and not a ms more.
    assert_eq!(
        late_at(1_000_000 + 599_999, 1_000_000, 0, setup, budget),
        Late::No
    );
    assert_eq!(
        late_at(1_000_000 + 600_001, 1_000_000, 0, setup, budget),
        Late::Setup(setup),
        "a setup that never reaches its first step is the setup's bound, not the budget's"
    );
    // The first step's command started at 2_000_000 - a thousand seconds into the setup, and 400 s
    // after the setup's bound would have ended an unstarted run. The budget runs from THERE, and
    // the setup's bound is behind it: the setup took none of the steps' time.
    let step = 2_000_000;
    assert_eq!(
        late_at(step + 1_799_999, 1_000_000, step, setup, budget),
        Late::No
    );
    assert_eq!(
        late_at(step + 1_800_001, 1_000_000, step, setup, budget),
        Late::Run,
        "the budget is the steps', from the first step's command"
    );
}

/// A fixture runner that never starts a step of its own - it waits to be stopped and says so.
struct NoStep;

impl GateRunner for NoStep {
    fn run(&self, _wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !ctl.stop.load(std::sync::atomic::Ordering::Relaxed)
            && std::time::Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        GateRun {
            steps: steps
                .iter()
                .map(|s| letibot_tokencore::store::MergeGateStep {
                    command: s.clone(),
                    outcome: letibot_tokencore::store::MergeGateOutcome::NotRun,
                    output: String::new(),
                    started_ms: 0,
                    elapsed_ms: 0,
                })
                .collect(),
            verdict: GateVerdict::Stopped("the daemon is stopping".into()),
        }
    }

    fn name(&self) -> String {
        "local".into()
    }
}

/// R748: a run whose setup never reaches its first step is ended at the SETUP's own bound, not at
/// the steps' budget - and it is unjudged, because the machine that could not start a gate judged
/// nothing about the code. The tip goes back to `gating` rather than halting the queue.
#[test]
fn a_gate_that_never_reaches_its_first_step_is_ended_at_the_setups_bound_and_unjudged() {
    let w = World::new("setup-bound");
    let mut e = env_with(Arc::new(NoStep), w.door.clone(), "a", auto_gate());
    Arc::get_mut(&mut e).unwrap().gate_setup_deadline = Duration::from_millis(300);
    // Generous: the steps' budget is not what ends this run.
    Arc::get_mut(&mut e).unwrap().gate_deadline = Duration::from_secs(30);
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    let started = std::time::Instant::now();
    run(&q, 1);
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the setup's own bound ended it, not the steps' budget"
    );
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(
        h.state,
        HealthState::Gating,
        "unjudged, not timed out: {h:?}"
    );
    assert!(h.evidence.contains("UNJUDGED"), "{}", h.evidence);
    assert!(
        h.evidence.contains("setup") && h.evidence.contains("300 ms"),
        "{}",
        h.evidence
    );
    assert!(
        h.gate_steps
            .iter()
            .all(|s| s.outcome == letibot_tokencore::store::MergeGateOutcome::NotRun),
        "no step ran: {:?}",
        h.gate_steps
    );
}

/// A gate that records when it ran and the budget it was handed. Named `local`, so it is a gate on
/// this machine and takes the box's lock.
#[derive(Default)]
struct RecordsBudget {
    ran: Mutex<Vec<(std::time::Instant, Duration)>>,
}

impl GateRunner for RecordsBudget {
    fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        self.ran
            .lock()
            .unwrap()
            .push((std::time::Instant::now(), ctl.budget));
        GreenGate.run(wt, steps, ctl)
    }
}

/// The queue's gate and `gate-at.sh` take the same box lock: a gate here waits while another
/// holds it, and its first step starts once it is let go.
#[test]
fn a_queue_gate_waits_for_the_box_gate_lock() {
    let w = World::new("boxlock");
    let lock = w.dir.0.join("gate.lock");
    let other = std::fs::File::create(&lock).unwrap();
    other.lock().unwrap();
    let gate = Arc::new(RecordsBudget::default());
    let mut e = env_with(gate.clone(), w.door.clone(), "a", auto_gate());
    Arc::get_mut(&mut e).unwrap().gate_lock = Some(lock.clone());
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    let stop = AtomicBool::new(false);
    assert_ne!(q.pass(&stop).unwrap(), Pass::LostLease);
    // A negative check: the gate running while another process holds the box's lock is the thing
    // that must NOT happen, and nothing follows it to wait for. It can pass falsely under load.
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        gate.ran.lock().unwrap().is_empty(),
        "the gate ran while another held the box's lock"
    );
    let released = std::time::Instant::now();
    drop(other);
    run(&q, 2);
    let ran = gate.ran.lock().unwrap();
    assert_eq!(ran.len(), 1, "the target's gate ran once the lock was free");
    assert!(ran[0].0 >= released);
}

/// `[queue] gate_deadline_minutes` is the run's budget; without it the daemon's own.
#[test]
fn the_gate_deadline_is_the_projects_setting() {
    let w = World::new("deadline-setting");
    let gate = Arc::new(RecordsBudget::default());
    let mut e = env(gate.clone(), w.door.clone(), "a");
    let settings = QueueSettings {
        gate_deadline: Some(Duration::from_secs(45 * 60)),
        auto_gate: true,
        ..QueueSettings::default()
    };
    Arc::get_mut(&mut e).unwrap().settings = Arc::new(move |_| Ok(settings.clone()));
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    run(&q, 1);
    let ran = gate.ran.lock().unwrap();
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].1, Duration::from_secs(45 * 60));
}

/// A target whose landing tree cannot be made ready is said : `target_unjudged`
/// once - not again on the passes after it.
#[test]
fn a_target_whose_landing_tree_cannot_be_made_is_said_once() {
    let w = World::new("nolanding");
    let mut e = env_with(Arc::new(GreenGate), w.door.clone(), "a", auto_gate());
    Arc::get_mut(&mut e).unwrap().landing_root = Arc::new(|_| Err("no room at the inn".into()));
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    run(&q, 3);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Blocked, "{h:?}");
    let said = w.door.warnings("target_unjudged");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("no room at the inn"), "{}", said[0]);
}

/// A merge row that does not rebase, or whose landing gate fails, is said.
#[test]
fn a_merge_row_that_conflicts_or_fails_its_gate_is_said() {
    let w = World::new("mergefail");
    // `c` edits a.txt; main then edits it too, so `c` no longer rebases.
    let (wt, base, _) = branch(&w.repo, "c", "c.txt");
    let head = commit(&wt, "a.txt", "theirs\n", "c edits a");
    w.enqueue("c", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("c", "test/a");
    commit(&w.repo, "a.txt", "ours\n", "main edits a");
    run(&q, 3);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Conflict
    );
    let said = w.door.warnings("merge_conflict");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("agent/c"), "{}", said[0]);

    // `f` adds the file the gate refuses: its landing gate fails.
    let (wt, base, head) = branch(&w.repo, "f", "broken");
    w.enqueue("f", &wt, &base, &head);
    run(&q, 1);
    let m = w.accept("f", "test/a");
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Failed
    );
    assert_eq!(w.door.warnings("merge_failed").len(), 1);
}

/// A merge row landed by hand settles - even while the target cannot
/// be judged, which is when `land_next` would never take it.
#[test]
fn a_merge_row_landed_by_hand_settles() {
    let w = World::new("byhand");
    let (wt, base, head) = branch(&w.repo, "h", "h.txt");
    w.enqueue("h", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("h", "test/a");
    // The target cannot be gated from here on, so the queue lands nothing.
    let mut e = env(Arc::new(LocalGate), w.door.clone(), "a");
    Arc::get_mut(&mut e).unwrap().landing_root = Arc::new(|_| Err("no room".into()));
    let q = RepoQueue::new(w.store(), w.repo.clone(), e);
    sh(&w.repo, &["merge", "--ff-only", "agent/h"]);
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Withdrawn, "{row:?}");
}

/// A branch merged by hand under NEW shas owes the target nothing, and the queue says so: the
/// patch check settles the row where the ancestry check cannot, and the author is told.
#[test]
fn a_branch_merged_by_hand_under_new_shas_settles_as_already_on_main() {
    let w = World::new("byhand-newshas");
    let (wt, base, head) = branch(&w.repo, "hn", "hn.txt");
    w.enqueue("hn", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("hn", "test/a");
    // The hand merge a rebase-and-merge leaves behind: the same patch on the target, its own sha.
    // The target moves first, so the replay cannot answer the branch's own commit object.
    commit(&w.repo, "moved.txt", "x\n", "main moves");
    sh(&w.repo, &["cherry-pick", &head]);
    let tip = w.tip();
    assert!(
        !git::is_ancestor(&w.repo, &head, &tip).unwrap(),
        "the branch's commit is not on the target - only its work is"
    );
    run(&q, 1);

    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Withdrawn, "{row:?}");
    let said = w.door.warnings("queue_already_on_target");
    assert_eq!(said.len(), 1, "the author is told, once: {said:?}");
    assert!(
        said[0].contains("agent/hn") && said[0].contains(&tip),
        "the notice names the branch and the tip it found it on: {}",
        said[0]
    );
    let moves: Vec<String> = w
        .store()
        .transitions("merge", &m)
        .unwrap()
        .into_iter()
        .filter(|t| t.to_state == "withdrawn")
        .map(|t| t.why)
        .collect();
    assert!(
        moves.iter().any(
            |why| why.contains("already on `main`") && why.contains("landed outside the queue")
        ),
        "the evidence says what settled it: {moves:?}"
    );
}

/// A branch that still carries work keeps its row: the check settles what is already on the
/// target and nothing else.
#[test]
fn a_branch_with_unlanded_patches_stays_queued() {
    let w = World::new("byhand-unlanded");
    let (wt, base, head) = branch(&w.repo, "ul", "ul.txt");
    w.enqueue("ul", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("ul", "test/a");
    // Another branch landed first, so the tip has moved and `ul` carries a commit it lacks.
    let (wt2, _, _) = branch(&w.repo, "other2", "other2.txt");
    sh(&w.repo, &["merge", "-q", "--ff-only", "agent/other2"]);
    let _ = wt2;
    // The target cannot be gated here, so nothing lands and the row waits its turn.
    let mut e = env(Arc::new(LocalGate), w.door.clone(), "a");
    Arc::get_mut(&mut e).unwrap().landing_root = Arc::new(|_| Err("no room".into()));
    let q = RepoQueue::new(w.store(), w.repo.clone(), e);
    run(&q, 2);

    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert!(
        w.door.warnings("queue_already_on_target").is_empty(),
        "nothing settled, so nothing was said"
    );
}

/// The target's own gate is not skipped by a row that settled: `main`'s new tip is gated on its
/// own account, whatever put the commits there.
#[test]
fn the_target_is_gated_on_the_tip_a_hand_merge_left() {
    let w = World::new("byhand-gate");
    let (wt, base, head) = branch(&w.repo, "hg", "hg.txt");
    w.enqueue("hg", &wt, &base, &head);
    let q = w.auto_worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("hg", "test/a");
    commit(&w.repo, "moved.txt", "x\n", "main moves");
    sh(&w.repo, &["cherry-pick", &head]);
    let tip = w.tip();
    // The settle is the first pass's; the tip's own gate is started there and applied by the next.
    run(&q, 2);

    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Withdrawn,
        "the row settled"
    );
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(
        h.sha, tip,
        "the target was judged where the hand merge left it: {h:?}"
    );
    assert_eq!(
        h.state,
        HealthState::Green,
        "and judged, not skipped: {h:?}"
    );
}

/// A branch already on the target is recognised ONCE - one move and one line, not a `landed <sha>`
/// written again on every pass, which is what the queue's log was full of.
#[test]
fn a_branch_already_on_the_target_is_recognised_once_and_not_on_every_pass() {
    let w = World::new("already");
    let (wt, base, head) = branch(&w.repo, "al", "al.txt");
    w.enqueue("al", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("al", "test/a");
    // Landed some other way - a hand `git merge --ff-only` - before the queue got to it.
    sh(&w.repo, &["merge", "-q", "--ff-only", "agent/al"]);
    run(&q, 2);
    let s = w.store();
    let moves = |s: &Store| s.transitions("merge", &m).unwrap();
    let recognised: Vec<String> = moves(&s)
        .into_iter()
        .filter(|t| t.to_state == "withdrawn" && t.from_state.as_deref() != Some("withdrawn"))
        .map(|t| t.why)
        .collect();
    assert_eq!(recognised.len(), 1, "one move: {recognised:?}");
    assert!(
        recognised[0].contains("it landed some other way"),
        "the sentence says why there was nothing to merge: {}",
        recognised[0]
    );
    // The passes after it have nothing to say: the log is one line, not one per pass.
    let before = moves(&s).len();
    run(&q, 3);
    assert_eq!(
        moves(&w.store()).len(),
        before,
        "a row already on the target is recognised once"
    );
}

/// The other route to the same fact: the row was TAKEN and the branch is on the target by the time
/// the landing looks. One conditional move to `landed` - and calling it again lands nothing.
#[test]
fn a_landing_that_finds_its_branch_on_the_target_moves_once() {
    let w = World::new("landing-already");
    let (wt, base, head) = branch(&w.repo, "la", "la.txt");
    w.enqueue("la", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("la", "test/a");
    let s = w.store();
    // Taken, and the branch went onto the target while the landing was in its way.
    s.move_merge(
        &m,
        MergeState::Queued,
        MergeState::Gating,
        &Move::new("test/a", "taken").set("owner", "test/a"),
        gate::now_ms(),
    )
    .unwrap();
    sh(&w.repo, &["merge", "-q", "--ff-only", "agent/la"]);
    let tip = w.tip();
    let landings = |s: &Store| -> Vec<String> {
        s.transitions("merge", &m)
            .unwrap()
            .into_iter()
            .filter(|t| t.to_state == "landed")
            .map(|t| t.why)
            .collect()
    };
    q.land(&s.merge_row(&m).unwrap().unwrap(), None).unwrap();
    let row = s.merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert_eq!(row.landed_sha.as_deref(), Some(tip.as_str()));
    let said = landings(&s);
    assert_eq!(said.len(), 1, "one landing: {said:?}");
    assert!(said[0].contains("already on `main`"), "{}", said[0]);
    assert!(said[0].contains("nothing to rebase"), "{}", said[0]);
    // The same call on the landed row is not a second landing.
    q.land(&s.merge_row(&m).unwrap().unwrap(), None).unwrap();
    assert_eq!(
        landings(&s).len(),
        1,
        "a landing is one conditional move, not a line per pass"
    );
}

/// A daemon that stops kills its gate and puts the row back in line - never left `taken`
/// for a restart to call `stale` while the orphan holds the build lock.
#[test]
fn a_stopping_daemon_kills_the_gate_and_the_row_goes_back_in_line() {
    let w = World::new("stop");
    let (wt, base, head) = branch(&w.repo, "s", "s.txt");
    w.enqueue("s", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("s", "test/a");
    // Main is green now; make the BRANCH's gate slow, then stop mid-gate.
    struct Slow;
    impl GateRunner for Slow {
        fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
            LocalGate.run(wt, &["sleep 60".to_string()], ctl);
            GateRun {
                steps: steps.iter().map(|_| gate::no_gate_row("x")).collect(),
                verdict: gate::GateVerdict::Stopped("the daemon is stopping".into()),
            }
        }
    }
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(Arc::new(Slow), w.door.clone(), "a"),
    );
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    std::thread::spawn(move || {
        // The stop has to land while the settle is working, and the settle's own progress is not
        // readable from here: this is the work it interrupts, not a fact to wait on.
        std::thread::sleep(Duration::from_millis(500));
        s2.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let started = std::time::Instant::now();
    q.settle(&stop).unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert_eq!(row.owner, "", "nobody's");
}

/// A gate that blocks, so a test can watch what a request does to a run that is going on. The local
/// runner kills the `sleep` on `ctl.stop`, so a stop is seen in a hundred milliseconds, not a minute.
struct Blocking;

impl GateRunner for Blocking {
    fn run(&self, wt: &Path, _steps: &[String], ctl: &GateControl) -> GateRun {
        LocalGate.run(wt, &["sleep 60".to_string()], ctl)
    }
}

/// A running gate's step is published for readers, and that is not work: a pass with nothing else to
/// do while a gate runs is idle, so the worker sleeps. Counting the publish as work made the worker
/// pass back to back for the whole gate - hundreds of `git` a minute, a third of a core.
#[test]
fn a_pass_while_a_gate_runs_and_nothing_else_moves_is_idle() {
    let w = World::new("gate-idle");
    let (wt, base, head) = branch(&w.repo, "gi", "gi.txt");
    w.enqueue("gi", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    w.accept("gi", "test/a");
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(Arc::new(Blocking), w.door.clone(), "a"),
    );
    let stop = AtomicBool::new(false);
    q.pass(&stop).unwrap();
    assert!(q.gate_in_flight(), "the landing's gate is running");
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while gate::running(&w.key()).is_none() && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        gate::running(&w.key()).is_some(),
        "the runner published its step"
    );
    // The first pass after the step appears publishes it; the ones after have nothing to do.
    q.pass(&stop).unwrap();
    assert_eq!(
        q.pass(&stop).unwrap(),
        Pass::Idle,
        "a running step is not work"
    );
    assert_eq!(q.pass(&stop).unwrap(), Pass::Idle);
    q.wind_down();
}

/// A model stops the gate of its own row: the worker notices on its next pass, kills the run, and the
/// row goes back in line carrying the REQUESTER's words - not the runner's `the daemon is stopping`.
#[test]
fn an_agent_stops_its_own_rows_gate_and_the_row_goes_back_in_line_with_the_reason() {
    let w = World::new("gate-stop");
    let (wt, base, head) = branch(&w.repo, "gs", "gs.txt");
    w.enqueue("gs", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("gs", "test/a");
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(Arc::new(Blocking), w.door.clone(), "a"),
    );
    let stop = AtomicBool::new(false);
    q.pass(&stop).unwrap();
    // The gate is running, and it says so where another process reads it.
    let live = w
        .store()
        .live_gate(&w.key())
        .unwrap()
        .expect("the running gate is published");
    assert_eq!(live.kind, "land");
    assert_eq!(live.entries(), vec![m.as_str()]);
    assert!(!live.stopping());
    // The row's own session asks, and nobody else could have.
    let refused = crate::mergequeue::verbs::stop_by(
        &w.store(),
        &w.key(),
        "agent:s-other",
        "not mine",
        &|_| {},
    )
    .expect_err("another agent's row");
    assert!(
        refused.contains("only the gate of its own row"),
        "{refused}"
    );
    crate::mergequeue::verbs::stop_by(
        &w.store(),
        &w.key(),
        "agent:s-gs",
        "the build thrashes",
        &|_| {},
    )
    .expect("its own row");
    // The worker's next passes: the kill, then its verdict.
    q.settle(&stop).unwrap();
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert!(
        row.evidence.starts_with(crate::mergequeue::serve::STOPPED),
        "{}",
        row.evidence
    );
    assert!(
        row.evidence.contains("agent:s-gs") && row.evidence.contains("the build thrashes"),
        "{}",
        row.evidence
    );
    assert!(
        !row.evidence.contains("the daemon is stopping"),
        "the requester's words, not the runner's: {}",
        row.evidence
    );
    // Nothing is running, and the row is not taken again the moment it is back in line.
    assert_eq!(w.store().live_gate(&w.key()).unwrap(), None);
    q.pass(&stop).unwrap();
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Queued,
        "a stopped row waits its window before it is gated again"
    );
}

/// The operator stops any gate - another session's row included - and the row it was for goes back in
/// line with the operator's words.
#[test]
fn the_operator_stops_any_rows_gate() {
    let w = World::new("gate-stop-operator");
    let (wt, base, head) = branch(&w.repo, "go", "go.txt");
    w.enqueue("go", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("go", "test/a");
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(Arc::new(Blocking), w.door.clone(), "a"),
    );
    let stop = AtomicBool::new(false);
    q.pass(&stop).unwrap();
    let said = crate::mergequeue::verbs::stop_by(
        &w.store(),
        &w.key(),
        "operator:head",
        "this box is needed for something else",
        &|_| {},
    )
    .expect("the operator stops any gate");
    assert!(said.contains("asked to stop"), "{said}");
    q.settle(&stop).unwrap();
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert!(
        row.evidence.contains("operator:head")
            && row
                .evidence
                .contains("this box is needed for something else"),
        "{}",
        row.evidence
    );
}

/// Withdrawing a row whose gate is running kills that gate: nothing is left building for a row that is
/// out of line, and the `stopped` verdict its worker then writes does not bring the row back.
#[test]
fn withdrawing_a_gated_row_kills_its_gate_and_the_row_stays_withdrawn() {
    let w = World::new("gate-withdraw");
    let (wt, base, head) = branch(&w.repo, "gw", "gw.txt");
    w.enqueue("gw", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("gw", "test/a");
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(Arc::new(Blocking), w.door.clone(), "a"),
    );
    let stop = AtomicBool::new(false);
    q.pass(&stop).unwrap();
    assert!(
        w.store().live_gate(&w.key()).unwrap().is_some(),
        "the gate is running"
    );
    let said = crate::mergequeue::verbs::withdraw_by(
        &w.store(),
        &m,
        "agent:s-gw",
        "not going anywhere",
        &|_| {},
    )
    .expect("a gating row is withdrawable");
    assert!(said.contains("stopped too"), "{said}");
    // The worker's next passes: the kill, then its verdict - which finds the row gone from `gating`.
    q.settle(&stop).unwrap();
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Withdrawn, "{row:?}");
    assert!(
        row.evidence.contains("not going anywhere"),
        "the withdrawer's words stand, not the stop's: {}",
        row.evidence
    );
    assert_eq!(
        w.store().live_gate(&w.key()).unwrap(),
        None,
        "nothing is running for a row that is out of line"
    );
}

/// A repository with no `origin` pushes nowhere, so the install step is skipped: a build installed
/// on this box while the landing was never sent is the one thing the install gate exists to stop.
#[test]
fn a_landing_with_no_origin_installs_nothing() {
    let w = World::new("no-origin");
    let marker = w.dir.0.join("installed");
    std::fs::write(
        w.repo.join("AGENTS.md"),
        format!(
            "## Merge gate\n\n```sh\ntest ! -f broken\ntouch {} # install-gate-build\n```\n",
            marker.display()
        ),
    )
    .unwrap();
    sh(&w.repo, &["commit", "-q", "-am", "an install step"]);
    let (wt, base, head) = branch(&w.repo, "p", "p.txt");
    w.enqueue("p", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("p", "test/a");
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert_eq!(row.pushed, "no `origin` to push to");
    assert!(!marker.exists(), "nothing installed that was not pushed");
    assert!(
        row.evidence.contains("Not installed") && row.evidence.contains("no `origin`"),
        "the row says why: {}",
        row.evidence
    );
    assert!(
        w.door.warnings("queue_push_failed").is_empty(),
        "a repository with no origin did not fail a push"
    );
}

/// Push after the gate, install only after the push.
#[test]
fn the_landing_pushes_then_installs_and_a_failed_push_installs_nothing() {
    let w = World::new("push");
    let origin = w.dir.0.join("origin.git");
    sh(
        &w.dir.0,
        &["init", "-q", "--bare", &origin.to_string_lossy()],
    );
    sh(
        &w.repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    sh(&w.repo, &["push", "-q", "origin", "main"]);
    let marker = w.dir.0.join("installed");
    std::fs::write(
        w.repo.join("AGENTS.md"),
        format!(
            "## Merge gate\n\n```sh\ntest ! -f broken\ntouch {} # install-gate-build\n```\n",
            marker.display()
        ),
    )
    .unwrap();
    sh(&w.repo, &["commit", "-q", "-am", "an install step"]);
    sh(&w.repo, &["push", "-q", "origin", "main"]);
    let (wt, base, head) = branch(&w.repo, "p", "p.txt");
    w.enqueue("p", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    assert!(!marker.exists(), "gating the target installs nothing");
    let m = w.accept("p", "test/a");
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert_eq!(
        sh(&origin, &["rev-parse", "main"]),
        w.tip(),
        "pushed: {}",
        row.pushed
    );
    assert!(marker.exists(), "installed after the push");

    // A push that fails: landed locally, said, and NOT installed.
    std::fs::remove_file(&marker).unwrap();
    sh(
        &w.repo,
        &["remote", "set-url", "origin", "/nonexistent/origin.git"],
    );
    let (wt, base, head) = branch(&w.repo, "q", "q.txt");
    w.enqueue("q", &wt, &base, &head);
    run(&q, 1);
    let m = w.accept("q", "test/a");
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(
        row.state,
        MergeState::LandedLocal,
        "landed on the target, not pushed: its own state"
    );
    assert!(row.pushed.contains("FAILED"), "{}", row.pushed);
    assert!(!marker.exists(), "nothing installed that was not pushed");
    assert!(
        !w.door.warnings("queue_push_failed").is_empty(),
        "and it was raised"
    );
    assert!(
        w.door.warnings("queue_blocked").is_empty(),
        "a landed branch blocks nothing"
    );
}

/// Another machine pushes to origin's target. The queue fetches before it lands, and a refused
/// push resets the local target to origin and requeues: both rows land and nothing is local only.
#[test]
fn landing_after_origin_moves_refetches_and_lands() {
    let w = World::new("origin-moves");
    let origin = w.dir.0.join("origin.git");
    sh(
        &w.dir.0,
        &["init", "-q", "--bare", &origin.to_string_lossy()],
    );
    sh(
        &w.repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    sh(&w.repo, &["push", "-q", "origin", "main"]);
    let (pwt, pbase, phead) = branch(&w.repo, "p", "p.txt");
    let (qwt, qbase, qhead) = branch(&w.repo, "q", "q.txt");
    w.enqueue("p", &pwt, &pbase, &phead);
    w.enqueue("q", &qwt, &qbase, &qhead);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let mp = w.accept("p", "test/a");
    let mq = w.accept("q", "test/a");

    // The other machine's push, after the queue last read the target.
    let mac = w.dir.0.join("mac");
    sh(
        &w.dir.0,
        &[
            "clone",
            "-q",
            "-b",
            "main",
            &origin.to_string_lossy(),
            &mac.to_string_lossy(),
        ],
    );
    letibot_tools::testing::repo_config(&mac);
    commit(&mac, "mac.txt", "from the mac\n", "from the mac");
    sh(&mac, &["push", "-q", "origin", "main"]);

    let state = |m: &str| w.store().merge_row(m).unwrap().unwrap().state;
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || {
            if [state(&mp), state(&mq)].iter().all(|s| !s.is_open()) {
                return true;
            }
            run(&q, 1);
            false
        }),
        "the two rows never closed: {:?}",
        [state(&mp), state(&mq)]
    );
    let rows = [
        w.store().merge_row(&mp).unwrap().unwrap(),
        w.store().merge_row(&mq).unwrap().unwrap(),
    ];
    for row in &rows {
        assert_eq!(row.state, MergeState::Landed, "{row:#?}");
    }
    let tip = sh(&origin, &["rev-parse", "main"]);
    assert_eq!(tip, w.tip(), "origin and the local target agree");
    for file in ["mac.txt", "p.txt", "q.txt"] {
        sh(&origin, &["cat-file", "-e", &format!("main:{file}")]);
    }

    // Origin moves again inside the fetch interval: the push is refused, the local target goes
    // back to origin's tip and the row lands on the next try, not `landed_local`.
    let (rwt, rbase, rhead) = branch(&w.repo, "r", "r.txt");
    w.enqueue("r", &rwt, &rbase, &rhead);
    run(&q, 1);
    let mr = w.accept("r", "test/a");
    sh(&mac, &["pull", "-q", "--ff-only", "origin", "main"]);
    commit(&mac, "mac2.txt", "again\n", "from the mac again");
    sh(&mac, &["push", "-q", "origin", "main"]);
    let mut requeued = false;
    crate::testing::wait_until(crate::testing::PATIENCE, || {
        let row = w.store().merge_row(&mr).unwrap().unwrap();
        requeued |= row.evidence.contains("was put back there");
        if !row.state.is_open() {
            return true;
        }
        run(&q, 1);
        false
    });
    let row = w.store().merge_row(&mr).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:#?}");
    let history = w.store().transitions("merge", &mr).unwrap();
    assert!(
        requeued || history.iter().any(|t| t.why.contains("was put back there")),
        "the refused push requeued it: {history:#?}"
    );
    assert_eq!(sh(&origin, &["rev-parse", "main"]), w.tip());
    sh(&origin, &["cat-file", "-e", "main:mac2.txt"]);
    sh(&origin, &["cat-file", "-e", "main:r.txt"]);
}

/// A push that fails is said even when the project has no install step
/// `).
#[test]
fn a_failed_push_with_no_install_step_is_said() {
    let w = World::new("push-noinstall");
    sh(
        &w.repo,
        &["remote", "add", "origin", "/nonexistent/origin.git"],
    );
    let (wt, base, head) = branch(&w.repo, "p", "p.txt");
    w.enqueue("p", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("p", "test/a");
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::LandedLocal, "{row:?}");
    let said = w.door.warnings("queue_push_failed");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("FAILED"), "{}", said[0]);
}

/// Forget the fetch clock, so the next pass reads origin now rather than up to `FETCH_EVERY`
/// later: the interval is the daemon's, not the fact's.
fn fetch_now(q: &RepoQueue) {
    q.fetched.lock().unwrap().clear();
}

/// A push that failed leaves the row `landed_local`, and no verb moved it again: a dead end. Each
/// pass reads origin, and the row settles `landed` once its own commit is on `origin`'s target -
/// the push went through later, or a person pushed it by hand.
#[test]
fn a_landed_local_row_settles_when_its_commit_is_found_on_origin() {
    let w = World::new("landed-local-settles");
    let origin = w.dir.0.join("origin.git");
    sh(
        &w.dir.0,
        &["init", "-q", "--bare", &origin.to_string_lossy()],
    );
    sh(
        &w.repo,
        &["remote", "add", "origin", "/nonexistent/origin.git"],
    );
    let (wt, base, head) = branch(&w.repo, "p", "p.txt");
    w.enqueue("p", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("p", "test/a");
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::LandedLocal, "{row:?}");
    let landed = row.landed_sha.clone().expect("the landing's own sha");
    assert_eq!(landed, w.tip());

    // Origin cannot be read, so the row stays where it is.
    fetch_now(&q);
    run(&q, 1);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::LandedLocal,
        "origin does not hold it yet"
    );

    // Origin is reachable again and a person pushes the target by hand.
    sh(
        &w.repo,
        &["remote", "set-url", "origin", &origin.to_string_lossy()],
    );
    sh(&w.repo, &["push", "-q", "origin", "main"]);
    fetch_now(&q);
    run(&q, 1);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert!(
        row.evidence.contains("the push was found on origin"),
        "{}",
        row.evidence
    );
    assert!(row.pushed.contains("found at"), "{}", row.pushed);
    assert_eq!(sh(&origin, &["rev-parse", "main"]), landed);
}

/// A landing that stops wakes the tree that enqueued its branch, once per entry, as a job's end
/// wakes its session: a push refused for good leaves the row `landed_local`, and its session is rung.
#[test]
fn a_landing_that_stops_rings_the_session_that_enqueued_it_once() {
    let w = World::new("push-rings");
    sh(
        &w.repo,
        &["remote", "add", "origin", "/nonexistent/origin.git"],
    );
    let (wt, base, head) = branch(&w.repo, "p", "p.txt");
    w.enqueue("p", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("p", "test/a");
    run(&q, 4);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::LandedLocal, "{row:?}");
    assert_eq!(
        *w.door.projects.lock().unwrap(),
        vec!["s-p".to_string()],
        "the enqueuing session was rung, once"
    );
}

// ===== Red target =====

/// In one repository, a red target HALTS BOTH queues. A branch reviewed and merged; a second
/// approved and waiting when main turns red goes back to review; a third enqueued while red is not
/// claimed; the red tip goes first; only the fix lands; green, all resumes.
#[test]
fn a_red_target_lands_nothing_but_its_fix_and_goes_first_in_review() {
    let w = World::new("red");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m1 = w.accept("one", "test/a");
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m1).unwrap().unwrap().state,
        MergeState::Landed
    );

    // `two` is reviewed and approved while main is green…
    let (wt2, base2, head2) = branch(&w.repo, "two", "two.txt");
    w.enqueue("two", &wt2, &base2, &head2);
    run(&q, 1);
    let m2 = w.accept("two", "test/a");
    // …and before it lands, a hand merge breaks main (the target is gated on every change, hand
    // merges included).
    commit(
        &w.repo,
        "broken",
        "x\n",
        "a hand commit that breaks the gate",
    );
    run(&q, 1);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Red, "{h:?}");
    let said = w.door.warnings("target_red");
    assert_eq!(said.len(), 1, "an emergency, said once: {said:?}");
    assert!(
        said[0].contains("approved branches go back to review"),
        "{}",
        said[0]
    );
    assert!(
        !crate::mergequeue::notices::health(&h).contains(crate::mergequeue::carry::LANDING_LACKS),
        "no ignored directories in this checkout: the notice says nothing about them"
    );
    assert_eq!(
        w.store().merge_row(&m2).unwrap().unwrap().state,
        MergeState::Moved,
        "a red target halts the merge queue: the approved branch goes back to review"
    );
    let rows = w.store().review_rows(Some(&w.key())).unwrap();
    let red = rows
        .iter()
        .find(|r| r.kind == ReviewKind::Target)
        .expect("the red tip is a review row")
        .clone();
    assert_eq!(red.state, ReviewState::Reviewing, "taken FIRST: {red:?}");
    let two = rows.iter().find(|r| r.id == "two").unwrap();
    assert_eq!(
        two.state,
        ReviewState::Waiting,
        "and the review queue is halted for it too: {two:?}"
    );
    let red_tip = w.tip();
    // Enqueue is never refused - but nothing claims it while red.
    let (wt3, base3, head3) = branch(&w.repo, "three", "three.txt");
    w.enqueue("three", &wt3, &base3, &head3);
    // Free a reviewer slot: the red tip's own reviewer rejects (the code is broken).
    let s = w.store();
    s.move_review(
        &red.id,
        ReviewState::Reviewing,
        ReviewState::Rejected,
        &Move::new("reviewer", "broken by the hand commit")
            .owned_by("test/a")
            .set("owner", ""),
        gate::now_ms(),
    )
    .unwrap();
    run(&q, 2);
    for id in ["two", "three"] {
        assert_eq!(
            w.store().review_row(id).unwrap().unwrap().state,
            ReviewState::Waiting,
            "`{id}` is not claimed while main is red"
        );
    }
    assert_eq!(w.tip(), red_tip);

    // The fix: a branch that removes `broken`, marked as fixing the red tip - the one thing that
    // moves.
    let fixwt = w.dir.0.join("wt-fix");
    sh(
        &w.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent/fix",
            &fixwt.to_string_lossy(),
            "main",
        ],
    );
    sh(&fixwt, &["rm", "-q", "broken"]);
    sh(&fixwt, &["commit", "-q", "-m", "fix the gate"]);
    let fixhead = sh(&fixwt, &["rev-parse", "HEAD"]);
    w.store()
        .enqueue_review(
            &NewReview {
                id: "fix".into(),
                repository: w.key(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-fix".into(),
                branch: "agent/fix".into(),
                worktree: Some(fixwt.display().to_string()),
                base_sha: red_tip.clone(),
                head_sha: fixhead,
                brief: "fix main".into(),
                priority: MergePriority::Urgent,
                fixes: Some(red_tip.clone()),
                evidence: "the fix".into(),
            },
            "test",
            gate::now_ms(),
        )
        .unwrap();
    run(&q, 1);
    let mfix = w.accept("fix", "test/a");
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&mfix).unwrap().unwrap().state,
        MergeState::Landed,
        "the fix lands on the red target"
    );
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Green);
    assert_eq!(
        w.door.warnings("target_green").len(),
        1,
        "green again, said once (R92.6)"
    );
    assert_eq!(
        w.store().review_row(&red.id).unwrap().unwrap().state,
        ReviewState::Withdrawn,
        "a rejected red-tip review is withdrawn on green too (R92.29)"
    );
    // Green again: the held reviews are claimed, and `two` is reviewed again against the tip.
    run(&q, 1);
    assert_eq!(
        w.store().review_row("two").unwrap().unwrap().state,
        ReviewState::Reviewing
    );
    let m2 = w.accept("two", "test/a");
    run(&q, 3);
    assert_eq!(
        w.store().merge_row(&m2).unwrap().unwrap().state,
        MergeState::Landed,
        "green again: the queue lands again"
    );
    assert_eq!(w.door.warnings("target_green").len(), 1, "still once");
}

/// The same sha red twice is said twice, and a restart re-gating it to the same verdict is
/// said once. A gate that reads the machine: red, green (the machine got
/// better), red again at the very same tip.
#[test]
fn the_same_sha_red_again_after_green_is_said_and_a_restart_is_not() {
    let w = World::new("redtwice");
    let flag = w.dir.0.join("sick");
    std::fs::write(&flag, "x").unwrap();
    std::fs::write(
        w.repo.join("AGENTS.md"),
        format!(
            "# agents\n\n## Merge gate\n\n```sh\ntest ! -f {}\n```\n",
            flag.display()
        ),
    )
    .unwrap();
    sh(&w.repo, &["add", "-A"]);
    sh(
        &w.repo,
        &["commit", "-q", "-m", "a gate that reads the machine"],
    );
    let q = w.auto_worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    assert_eq!(w.door.warnings("target_red").len(), 1);
    assert_eq!(w.door.repositories.lock().unwrap().len(), 1);

    // A restarted daemon re-gates the red tip (`regate_at_start`) and finds it red again: nothing
    // is said or rung a second time.
    let q2 = {
        let env = env_with(Arc::new(LocalGate), w.door.clone(), "a", auto_gate());
        RepoQueue::new(w.store(), w.repo.clone(), env)
    };
    at_start(&w, &auto_gate(), gate::now_ms());
    run(&q2, 2);
    assert_eq!(
        w.door.warnings("target_red").len(),
        1,
        "a restart is not news"
    );
    assert_eq!(w.door.repositories.lock().unwrap().len(), 1, "nor a ring");

    // Green at the same tip, then red again at the same tip: said, and reviewed again.
    std::fs::remove_file(&flag).unwrap();
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    run(&q2, 1);
    assert_eq!(w.door.warnings("target_green").len(), 1);
    std::fs::write(&flag, "x").unwrap();
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    run(&q2, 1);
    let said = w.door.warnings("target_red");
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[1].contains("RED again"), "{}", said[1]);
    let red = w
        .store()
        .review_rows(Some(&w.key()))
        .unwrap()
        .into_iter()
        .find(|r| r.kind == ReviewKind::Target)
        .unwrap();
    assert!(
        matches!(red.state, ReviewState::Waiting | ReviewState::Reviewing),
        "the withdrawn red-tip review is open again: {red:?}"
    );
}

/// A `[queue]` that does not parse is said once per error, not every pass.
#[test]
fn unreadable_queue_settings_are_said_once_per_error() {
    let w = World::new("settings");
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut e = env(Arc::new(GreenGate), w.door.clone(), "a");
    let m = n.clone();
    Arc::get_mut(&mut e).unwrap().settings = Arc::new(move |_| {
        if m.load(std::sync::atomic::Ordering::Relaxed) < 2 {
            Err("bad toml at line 3".into())
        } else {
            Err("bad toml at line 4".into())
        }
    });
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    for _ in 0..2 {
        run(&q, 1);
        n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    assert_eq!(w.door.warnings("queue_settings_unreadable").len(), 1);
    run(&q, 3);
    let said = w.door.warnings("queue_settings_unreadable");
    assert_eq!(said.len(), 2, "a changed error is said: {said:?}");
}

/// One repository's red target does not stop another's landings - two
/// repositories, two leases, two workers.
#[test]
fn a_red_target_in_one_repository_does_not_stop_another() {
    let a = World::new("red-a");
    let b = World::new("red-b");
    commit(&a.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&b.repo, "ok", "ok.txt");
    b.enqueue("ok", &wt, &base, &head);
    let qa = a.auto_worker(Arc::new(LocalGate), "a");
    let qb = b.worker(Arc::new(LocalGate), "a");
    run(&qa, 1);
    run(&qb, 1);
    let m = b.accept("ok", "test/a");
    run(&qa, 1);
    run(&qb, 2);
    assert_eq!(
        a.store()
            .target_health(&a.key(), "main")
            .unwrap()
            .unwrap()
            .state,
        HealthState::Red
    );
    assert_eq!(
        b.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Landed
    );
}

/// A re-gate of a red tip is not a verdict: until it says green, a branch is not claimed for a
/// review whose approval the same red would spend at once.
#[test]
fn a_red_tip_being_gated_again_still_holds_its_branch_reviews() {
    for (halted, tag) in [(true, "regate-red"), (false, "regate-plain")] {
        let w = World::new(tag);
        let (wt, base, head) = branch(&w.repo, "two", "two.txt");
        w.enqueue("two", &wt, &base, &head);
        // An unjudged retry row, so the pass reads it and starts no gate of its own.
        let mut evidence = format!("{UNJUDGED_RETRY}: the host did not answer");
        if halted {
            evidence = format!("{evidence}; {STILL_HALTED}");
        }
        w.store()
            .set_target_health(
                &TargetHealth {
                    repository: w.key(),
                    target: "main".into(),
                    sha: w.tip(),
                    state: HealthState::Gating,
                    checked_ms: gate::now_ms(),
                    evidence,
                    gate_steps: vec![],
                },
                "test",
            )
            .unwrap();
        let q = w.worker(Arc::new(LocalGate), "a");
        run(&q, 1);
        let two = w.store().review_row("two").unwrap().unwrap();
        let want = match halted {
            true => ReviewState::Waiting,
            false => ReviewState::Reviewing,
        };
        assert_eq!(two.state, want, "{tag}: {two:?}");
    }
}

/// Both re-gate doors mark a red tip as still halting, and neither marks a tip that was not red.
#[test]
fn both_regate_doors_keep_a_red_tip_halting() {
    let w = World::new("regate-doors");
    let red = |sha: String| TargetHealth {
        repository: w.key(),
        target: "main".into(),
        sha,
        state: HealthState::Red,
        checked_ms: gate::now_ms(),
        evidence: "red".into(),
        gate_steps: vec![],
    };
    let health = || w.store().target_health(&w.key(), "main").unwrap().unwrap();
    w.store().set_target_health(&red(w.tip()), "test").unwrap();
    at_start(&w, &QueueSettings::default(), gate::now_ms());
    assert!(halts_reviews(&health()), "{:?}", health());
    w.store().set_target_health(&red(w.tip()), "test").unwrap();
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    assert!(halts_reviews(&health()), "{:?}", health());
    w.store()
        .set_target_health(
            &TargetHealth {
                state: HealthState::Green,
                ..red(w.tip())
            },
            "test",
        )
        .unwrap();
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    assert!(!halts_reviews(&health()), "{:?}", health());
}

// ===== A red tip's automatic re-gates are a budget =====

/// The row a tip judged red leaves.
fn a_red_tip(w: &World, sha: &str) -> TargetHealth {
    TargetHealth {
        repository: w.key(),
        target: "main".into(),
        sha: sha.into(),
        state: HealthState::Red,
        checked_ms: gate::now_ms(),
        evidence: "`cargo test` failed".into(),
        gate_steps: vec![],
    }
}

/// A daemon that takes the queue re-gates a red tip within a budget and then stops: the incident
/// was a lease that flapped ~25 times in a day, each take running the whole suite again on a red
/// `main` until every gate on the box was fighting every other.
#[test]
fn a_red_tip_is_re_gated_at_most_the_budget_then_waits_for_a_person() {
    let w = World::new("regate-budget");
    let sha = w.tip();
    let settings = auto_gate();
    assert_eq!(settings.gate_regates, 2, "the default budget");
    let t0 = gate::now_ms();

    // Two takes re-gate it, and the second only once the growing wait has passed.
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    assert_eq!(
        at_start(&w, &settings, t0).regated,
        vec!["main".to_string()]
    );
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    let flapped = at_start(&w, &settings, t0 + 1_000);
    assert!(flapped.regated.is_empty(), "inside the wait: {flapped:?}");
    assert_eq!(
        crate::mergequeue::verbs::regate_backoff_ms(1),
        10 * 60 * 1000,
        "the wait after the first re-gate"
    );
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    let second = at_start(&w, &settings, t0 + 10 * 60 * 1000 + 1);
    assert_eq!(second.regated, vec!["main".to_string()], "{second:?}");

    // The budget is spent: no gate, the verdict is kept, and the person is told once.
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    let parked = at_start(&w, &settings, t0 + 3 * 3_600_000);
    assert!(parked.regated.is_empty(), "{parked:?}");
    assert_eq!(parked.parked.len(), 1, "{parked:?}");
    assert_eq!(parked.parked[0].0, "main");
    assert!(
        parked.parked[0].1.contains("a person has to act"),
        "{}",
        parked.parked[0].1
    );
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Red, "the verdict it earned is kept");
    assert!(
        halts_reviews(&h),
        "and a red tip still halts its review queue"
    );
    assert!(h.evidence.contains("a person has to act"), "{}", h.evidence);

    // A later take is silent: nothing gated, nothing said twice.
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    let later = at_start(&w, &settings, t0 + 6 * 3_600_000);
    assert!(
        later.regated.is_empty() && later.parked.is_empty(),
        "{later:?}"
    );
}

/// A new tip is a new question, and a person's `regate` restarts the budget they own.
#[test]
fn a_new_tip_and_a_persons_regate_each_start_the_budget_again() {
    let w = World::new("regate-budget-reset");
    let settings = auto_gate();
    let sha = w.tip();
    let mut now = gate::now_ms();
    // Spend the budget on the first tip.
    for _ in 0..3 {
        w.store()
            .set_target_health(&a_red_tip(&w, &sha), "test")
            .unwrap();
        at_start(&w, &settings, now);
        now += 4 * 3_600_000;
    }
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    assert!(at_start(&w, &settings, now).regated.is_empty(), "spent");

    // A person regates: the count starts over, so the queue may gate it twice again.
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    w.store()
        .set_target_health(&a_red_tip(&w, &sha), "test")
        .unwrap();
    assert_eq!(
        at_start(&w, &settings, now + 1).regated,
        vec!["main".to_string()],
        "a person's verb restarts the budget"
    );

    // And a tip that is not the one that was parked is gated as usual.
    let moved = commit(&w.repo, "a.txt", "two\n", "main moves");
    now += 4 * 3_600_000;
    w.store()
        .set_target_health(&a_red_tip(&w, &moved), "test")
        .unwrap();
    assert_eq!(
        at_start(&w, &settings, now).regated,
        vec!["main".to_string()],
        "a new tip is a new question"
    );
}

// ===== A gate's own life: its deadline, its row, and the tip it judges =====

/// A runner that ignores its own deadline and waits to be stopped, which is what the real one is
/// inside a call that never returns. Nothing but the worker's clock can end it, and the verdict is
/// the worker's to name.
struct StuckGate;

impl GateRunner for StuckGate {
    fn run(&self, _wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        // Its step's command has started: the run's budget is armed, and from here only the worker's
        // clock can end it (R748).
        ctl.arm_at_step();
        // Three seconds, not a minute: long enough that only a stop ends it in these tests, short
        // enough that a gate they forget to end costs the suite seconds rather than a minute.
        let until = std::time::Instant::now() + Duration::from_secs(3);
        while !ctl.stop.load(std::sync::atomic::Ordering::Relaxed)
            && std::time::Instant::now() < until
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        GateRun {
            steps: steps
                .iter()
                .map(|s| letibot_tokencore::store::MergeGateStep {
                    command: s.clone(),
                    outcome: letibot_tokencore::store::MergeGateOutcome::NotRun,
                    output: String::new(),
                    started_ms: 0,
                    elapsed_ms: 0,
                })
                .collect(),
            verdict: GateVerdict::Stopped("the daemon is stopping".into()),
        }
    }

    fn name(&self) -> String {
        "local".into()
    }
}

/// One deadline covers the whole run, and it is the WORKER's clock that keeps it: a gate whose
/// thread is stuck inside one call still ends, and what it says is `timed_out` - not `stopped`,
/// which is what the runner's own last words were.
#[test]
fn a_gate_past_its_deadline_is_ended_and_reported_timed_out_even_when_its_runner_ignores_it() {
    let w = World::new("deadline-across");
    let mut e = env_with(Arc::new(StuckGate), w.door.clone(), "a", auto_gate());
    Arc::get_mut(&mut e).unwrap().gate_deadline = Duration::from_millis(300);
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    let started = std::time::Instant::now();
    run(&q, 1);
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the worker ended the gate, not the runner's own clock"
    );
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::TimedOut, "{h:?}");
    assert!(h.evidence.contains("deadline"), "{}", h.evidence);
}

/// A runner that says `stopped` though nobody stopped it, and counts its runs.
struct StopsItself(Arc<std::sync::atomic::AtomicUsize>);

impl GateRunner for StopsItself {
    fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        // Past a few runs the test has failed: a green ends a regression instead of hanging it.
        if self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 3 {
            return GreenGate.run(wt, steps, ctl);
        }
        GateRun {
            steps: vec![],
            verdict: GateVerdict::Stopped("the daemon is stopping".into()),
        }
    }

    fn name(&self) -> String {
        "local".into()
    }
}

/// A gate that ends as `stopped` with no stop asked for is unjudged and waits out the retry
/// window: gated again at once, it would be re-gated for ever.
#[test]
fn a_gate_that_stops_itself_is_unjudged_and_not_gated_again_at_once() {
    let w = World::new("stops-itself");
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let q = w.auto_worker(Arc::new(StopsItself(runs.clone())), "a");
    run(&q, 3);
    assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Gating, "{h:?}");
    assert!(h.evidence.contains("UNJUDGED"), "{}", h.evidence);
    assert!(h.evidence.contains("nobody stopped it"), "{}", h.evidence);
}

/// A published gate row with no run behind it is cleared by the daemon holding the lease - it is
/// what a head draws `6866m32s so far` from, and the counter has to be the run's, not a dead one's.
#[test]
fn a_published_gate_row_nobody_is_running_is_cleared() {
    let w = World::new("stray-row");
    w.store()
        .gate_began(&letibot_tokencore::store::LiveGate {
            repository: w.key(),
            run_id: "e74362d9-1700000000000".into(),
            kind: "target".into(),
            target: "main".into(),
            entry: String::new(),
            sha: w.tip(),
            host: "lab2x1".into(),
            dir: "/build/gate/x/target".into(),
            step: 4,
            of_step: 6,
            command: "cargo test".into(),
            step_ms: 1,
            started_ms: 1,
            stop_by: String::new(),
            stop_why: String::new(),
            owner: String::new(),
            owner_pid: 0,
            owner_host: String::new(),
            pid: 0,
        })
        .unwrap();
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let live = w.store().live_gate(&w.key()).unwrap();
    let stale = live
        .as_ref()
        .is_some_and(|g| g.run_id == "e74362d9-1700000000000");
    assert!(!stale, "the row of a run that is over is gone: {live:?}");
}

/// A target's gate judges ONE tip, and a tip that moved under it - another machine landing on the
/// target - stops it: the run can only judge a commit nobody is waiting for, and the new head is
/// gated as usual.
#[test]
fn a_target_gate_whose_tip_moved_is_stopped_and_the_new_head_is_gated() {
    let w = World::new("superseded");
    // `origin` is this repository itself, so a commit to `main` IS another machine landing.
    let here = w.repo.display().to_string();
    sh(&w.repo, &["remote", "add", "origin", &here]);
    let q = w.auto_worker(Arc::new(StuckGate), "a");
    let stop = AtomicBool::new(false);
    // The gate on the first tip starts and waits.
    assert_ne!(q.pass(&stop).unwrap(), Pass::LostLease);
    assert!(q.gate_in_flight(), "the premise: a gate is running");
    let moved = commit(&w.repo, "b.txt", "theirs\n", "another machine lands");
    // The next passes fetch origin, find the target elsewhere, and stop the run. Passes, not
    // `settle`: a second run on the new head is what this leaves behind, and `settle` waits for
    // every gate a pass starts.
    for _ in 0..6 {
        assert_ne!(q.pass(&stop).unwrap(), Pass::LostLease);
        if !q.gate_in_flight() {
            continue;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(
        h.sha, moved,
        "the health follows the tip the target has now: {h:?}"
    );
    let why: Vec<String> = w
        .store()
        .transitions("target", "main")
        .unwrap()
        .into_iter()
        .map(|t| t.why)
        .collect();
    assert!(
        why.iter().all(|w| !w.contains("TIMED OUT")),
        "the run judged nothing about the old tip: {why:?}"
    );
    // What the stop said, as the queue published it: a move of the target whose words are the
    // supersede (the health row itself is overwritten by the gate the new tip starts).
    let said: Vec<String> = w
        .door
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            SessionEvent::QueueMoved { queue, why, .. } if queue == "target" => Some(why.clone()),
            _ => None,
        })
        .collect();
    assert!(
        said.iter().any(|w| w.contains(super::SUPERSEDED)),
        "the run that judged the old tip was stopped as superseded: {said:?}"
    );
}

// ===== : a gate that cannot judge, a rewritten target, a re-gate =====

/// A gate whose build and tests passed and which then found no binary is UNJUDGED, not red:
/// `blocked` with the setup named first, a `gate_setup_failed` raise, nothing lands.
#[test]
fn a_gate_whose_own_setup_fails_after_the_build_is_unjudged_not_red_and_lands_nothing() {
    let w = World::new("setup");
    std::fs::write(
        w.repo.join("gate.sh"),
        "echo 'test result: ok. 3 passed; 0 failed'\necho '    Finished `release` profile'\n\
         echo \"merge gate: FAIL: no binary at $PWD/target/release/letidb after a successful build\" >&2\n\
         exit 1\n",
    )
    .unwrap();
    std::fs::write(
        w.repo.join("AGENTS.md"),
        "# agents\n\n## Merge gate\n\n```sh\nsh gate.sh\n```\n",
    )
    .unwrap();
    sh(&w.repo, &["add", "-A"]);
    sh(
        &w.repo,
        &["commit", "-q", "-m", "a gate that names the wrong binary"],
    );
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Blocked, "{h:?}");
    assert!(
        h.evidence
            .starts_with(crate::mergequeue::setup::GATE_SETUP_FAILED),
        "{}",
        h.evidence
    );
    assert!(h.evidence.contains("no binary at"), "{}", h.evidence);
    assert!(w.door.warnings("target_red").is_empty(), "not an emergency");
    assert_eq!(w.door.warnings("gate_setup_failed").len(), 1);
    assert!(
        w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .all(|r| r.kind != ReviewKind::Target),
        "no reviewer is sent to find what in the code broke it"
    );
    let m = w.accept("one", "test/a");
    let tip = w.tip();
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Queued,
        "nothing lands on an unjudged target"
    );
    assert_eq!(w.tip(), tip);
}

/// A git worktree does not carry gitignored files, so a gate that needs one is red. The red notice
/// names what the checkout has and the landing tree lacks, and
/// `[queue] gate_carry` brings it in so the same gate passes.
#[test]
fn a_gate_that_needs_an_ignored_input_is_told_its_name_and_passes_once_it_is_carried() {
    let w = World::new("carry");
    std::fs::write(w.repo.join(".gitignore"), "images/\n").unwrap();
    std::fs::write(
        w.repo.join("AGENTS.md"),
        "# agents\n\n## Merge gate\n\n```sh\ntest -f images/rootfs.ext4\n```\n",
    )
    .unwrap();
    sh(&w.repo, &["add", "-A"]);
    sh(
        &w.repo,
        &["commit", "-q", "-m", "a gate that boots the image"],
    );
    std::fs::create_dir_all(w.repo.join("images")).unwrap();
    std::fs::write(w.repo.join("images/rootfs.ext4"), "rootfs\n").unwrap();

    let q = w.auto_worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Red, "{h:?}");
    let sentence = "The landing tree has no `images/` (gitignored, present in your checkout); if \
                    the gate needs them, set `[queue] gate_carry` in the project's \
                    `leticode.toml`.";
    assert!(h.evidence.ends_with(sentence), "{}", h.evidence);
    let notice = crate::mergequeue::notices::health(&h);
    assert!(notice.starts_with("EMERGENCY"), "{notice}");
    assert_eq!(notice.matches(sentence).count(), 1, "{notice}");

    // The project names it; the next tip is gated with it carried, and passes.
    let carrying = QueueSettings {
        gate_carry: vec!["images".into()],
        auto_gate: true,
        ..Default::default()
    };
    let q = w.worker_with(Arc::new(LocalGate), "a", carrying);
    commit(&w.repo, "a.txt", "two\n", "main moves");
    run(&q, 1);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Green, "{h:?}");
    let carried = git::landing_dir_in(&w.dir.0.join("landing"), &w.repo).join("images");
    let m = std::fs::symlink_metadata(&carried).unwrap();
    assert!(
        m.is_dir() && !m.file_type().is_symlink(),
        "a copy, never a link"
    );
}

/// An amended target supersedes the review of its old red tip: withdrawn as `superseded by <the
/// new tip>`, never `blocked` on a commit that is gone, and the new tip is gated.
#[test]
fn an_amended_target_supersedes_the_review_of_its_old_red_tip_and_gates_the_new_one() {
    let w = World::new("amend");
    let red = commit(&w.repo, "broken", "x\n", "a commit that breaks the gate");
    let q = w.auto_worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let rows = w.store().review_rows(Some(&w.key())).unwrap();
    let old = rows
        .iter()
        .find(|r| r.kind == ReviewKind::Target)
        .expect("the red tip is reviewed")
        .clone();
    assert_eq!(old.head_sha, red);
    // A review of a commit that no longer exists at all, blocked the way pg-noop's was.
    w.store()
        .enqueue_review(
            &NewReview {
                id: "red-main-gone".into(),
                repository: w.key(),
                target: "main".into(),
                kind: ReviewKind::Target,
                session_id: String::new(),
                branch: "main".into(),
                worktree: None,
                base_sha: String::new(),
                head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
                brief: "red".into(),
                priority: MergePriority::Urgent,
                fixes: None,
                evidence: "red".into(),
            },
            "test",
            gate::now_ms(),
        )
        .unwrap();
    assert!(
        w.store()
            .move_review(
                "red-main-gone",
                ReviewState::Waiting,
                ReviewState::Blocked,
                &Move::new("test", "git checkout …: fatal: unable to read tree"),
                gate::now_ms(),
            )
            .unwrap()
    );
    // The amend: same tree, new commit - the old tip is no longer `main`'s history.
    sh(
        &w.repo,
        &["commit", "-q", "--amend", "-m", "the same break, amended"],
    );
    let amended = w.tip();
    assert_ne!(amended, red);
    run(&q, 1);
    let s = w.store();
    let was = s.review_row(&old.id).unwrap().unwrap();
    assert_eq!(was.state, ReviewState::Withdrawn, "{was:?}");
    let moves = s.transitions("review", &old.id).unwrap();
    let why = &moves.last().unwrap().why;
    assert!(
        why.starts_with(&format!("superseded by {amended}")),
        "{why}"
    );
    let gone = s.review_row("red-main-gone").unwrap().unwrap();
    assert_eq!(gone.state, ReviewState::Withdrawn, "{gone:?}");
    let h = s.target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.sha, amended, "the new tip was gated");
    assert_eq!(h.state, HealthState::Red);
    assert!(
        s.review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .any(|r| r.kind == ReviewKind::Target && r.head_sha == amended && r.state.is_open()),
        "the new red tip is the one under review"
    );
}

/// A judged tip is gated again on request, and by a daemon taking the queue.
/// The red here is not in the code - the gate reads a file outside the repository - so the tip never
/// changes. Before: no verb existed, and a new lease holder left a tip judged red alone, for ever.
#[test]
fn a_judged_tip_is_gated_again_on_request_and_when_a_daemon_takes_the_queue() {
    let w = World::new("regate");
    let flag = w.dir.0.join("the-machine-is-sick");
    std::fs::write(&flag, "x").unwrap();
    std::fs::write(
        w.repo.join("AGENTS.md"),
        format!(
            "# agents\n\n## Merge gate\n\n```sh\ntest ! -f {}\n```\n",
            flag.display()
        ),
    )
    .unwrap();
    sh(&w.repo, &["add", "-A"]);
    sh(
        &w.repo,
        &["commit", "-q", "-m", "a gate that reads the machine"],
    );
    let q = w.auto_worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let health = || w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health().state, HealthState::Red);
    std::fs::remove_file(&flag).unwrap();
    run(&q, 2);
    assert_eq!(health().state, HealthState::Red, "the tip did not change");

    // `/queue regate` (and the tool's verb): gated again at the same tip.
    let said =
        crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
            .unwrap();
    assert!(said.contains("gated again"), "{said}");
    run(&q, 1);
    assert_eq!(health().state, HealthState::Green);
    assert!(
        w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .filter(|r| r.kind == ReviewKind::Target)
            .all(|r| r.state == ReviewState::Withdrawn),
        "green again: the red tip's review is withdrawn"
    );

    // A daemon taking the queue re-gates a tip judged red (here: sick again), and leaves green.
    std::fs::write(&flag, "x").unwrap();
    assert!(
        at_start(&w, &auto_gate(), gate::now_ms())
            .regated
            .is_empty(),
        "a green tip is not in doubt"
    );
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    run(&q, 1);
    assert_eq!(health().state, HealthState::Red);
    std::fs::remove_file(&flag).unwrap();
    assert_eq!(
        at_start(&w, &auto_gate(), gate::now_ms()).regated,
        vec!["main".to_string()]
    );
    run(&q, 1);
    assert_eq!(health().state, HealthState::Green);
}

/// A red target puts its sentence on a session, not only on a bell. A ring wakes a project's roots
/// and leaves what happened to the store.
#[test]
fn a_red_target_is_told_to_a_session_not_only_rung() {
    let w = World::new("redwords");
    *w.door.delivers.lock().unwrap() = true;
    commit(&w.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&w.repo, "b", "b.txt");
    w.enqueue("b", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);

    let told = w.door.delivered.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "one delivery, once: {told:?}");
    assert_eq!(told[0].0, w.key(), "to the repository the target is");
    assert!(
        told[0].1.contains("RED"),
        "the words name the state: {}",
        told[0].1
    );
    assert!(
        told[0].1.contains("cargo") || told[0].1.contains("gate"),
        "and the failing step, so the reader knows what broke: {}",
        told[0].1
    );
    // The card is still the record - a session missing the message finds it there.
    assert_eq!(w.door.warnings("target_red").len(), 1, "one card too");
}

/// A red target rings its project's root sessions, once per red tip; a branch blocked in
/// review rings the root of its tree, once. FAILS before : the only door was
/// `raise`, a warning on every hub that no model reads.
#[test]
fn a_red_target_and_a_blocked_review_ring_the_project_once_each() {
    let w = World::new("ring");
    commit(&w.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&w.repo, "b", "b.txt");
    w.enqueue("b", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);
    assert_eq!(
        *w.door.repositories.lock().unwrap(),
        vec![w.key()],
        "the red tip rang the repository's roots once"
    );
    let r = w.store().review_row("b").unwrap().unwrap();
    assert!(
        w.store()
            .move_review(
                "b",
                r.state,
                ReviewState::Blocked,
                &Move::new("test", "no reviewer could start").set("failure", "no VM"),
                gate::now_ms(),
            )
            .unwrap()
    );
    run(&q, 3);
    assert_eq!(
        *w.door.projects.lock().unwrap(),
        vec!["s-b".to_string(), "s-b".to_string()],
        "once for waiting behind the red tip, once for its own block"
    );
    assert_eq!(w.door.repositories.lock().unwrap().len(), 1, "still once");
}

/// The red tip's review row, moved by hand to the reviewer's reject, with the fixer it opened.
fn reject_red_tip(w: &World, fixer: Option<&str>) -> String {
    let red = w
        .store()
        .review_rows(Some(&w.key()))
        .unwrap()
        .into_iter()
        .find(|r| r.kind == ReviewKind::Target)
        .expect("the red tip is a review row");
    let mut mv = Move::new("reviewer", "broken by the hand commit")
        .owned_by(red.owner.clone())
        .set("owner", "");
    if let Some(f) = fixer {
        mv = mv.set("fixes", f);
    }
    assert!(
        w.store()
            .move_review(
                &red.id,
                red.state,
                ReviewState::Rejected,
                &mv,
                gate::now_ms()
            )
            .unwrap()
    );
    red.head_sha
}

/// A red target wakes every session with a row behind it once, and again once when the fixer's
/// branch is rejected: the rows never move, so nothing else would wake them.
#[test]
fn a_red_target_and_its_rejected_fix_wake_every_session_waiting_behind_it_once_each() {
    let w = World::new("behind");
    commit(&w.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&w.repo, "b", "b.txt");
    w.enqueue("b", &wt, &base, &head);
    let (wt2, base2, head2) = branch(&w.repo, "c", "c.txt");
    w.enqueue("c", &wt2, &base2, &head2);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);
    let rung = |w: &World| {
        let mut p = w.door.projects.lock().unwrap().clone();
        p.sort();
        p
    };
    assert_eq!(rung(&w), vec!["s-b", "s-c"], "one wake each at red");
    run(&q, 3);
    assert_eq!(rung(&w).len(), 2, "and only once");

    let red = reject_red_tip(&w, Some("s-fixer"));
    run(&q, 2);
    assert_eq!(rung(&w).len(), 2, "a fixer at work is no stop");
    let (fb, fwt) = a_fix_tree(&w, &red, "f1");
    commit(&fwt, "fix.txt", "f\n", "try a fix");
    fix_branch(&w, "fix1", &fb, &fwt, &red);
    run(&q, 1);
    let f = w.store().review_row("fix1").unwrap().unwrap();
    assert!(
        w.store()
            .move_review(
                "fix1",
                f.state,
                ReviewState::Rejected,
                &Move::new("reviewer", "rejected: it does not remove `broken`")
                    .owned_by(f.owner.clone())
                    .set("owner", ""),
                gate::now_ms(),
            )
            .unwrap()
    );
    run(&q, 3);
    assert_eq!(
        rung(&w),
        vec!["s-b", "s-b", "s-c", "s-c"],
        "a rejected fixer wakes every waiter once more"
    );
    let b =
        &crate::mergequeue::behind::behind(&w.store(), Some(&w.key()), gate::now_ms()).unwrap()[0];
    let mine: Vec<_> = b.waiting.iter().filter(|x| x.session == "s-b").collect();
    let said = crate::mergequeue::behind::told(b, &mine);
    for part in ["`main`", "red", "because", "rejected", "`b`", "Next: "] {
        assert!(said.contains(part), "`{part}`: {said}");
    }
}

/// A fixer that ended without a branch in review is a stop, once its grace is over.
#[test]
fn a_fixer_that_ends_without_a_branch_is_a_stop_after_its_grace() {
    let w = World::new("gaveup");
    commit(&w.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&w.repo, "b", "b.txt");
    w.enqueue("b", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);
    reject_red_tip(&w, Some("s-fixer"));
    w.store()
        .put_subagent_run(&letibot_tokencore::store::SubagentRun {
            child_id: "s-fixer".into(),
            parent_id: "s-queue".into(),
            state: "done".into(),
            prompt: "fix main".into(),
            spec_json: "{}".into(),
            instance: "test".into(),
            resumes: 0,
            outcome: Some("I could not".into()),
            later_answer: None,
            delivered: false,
            stopped_by: None,
            started_ms: 1,
            updated_ms: 1,
        })
        .unwrap();
    let now = gate::now_ms();
    let fix = |at: u64| {
        crate::mergequeue::behind::behind(&w.store(), Some(&w.key()), at).unwrap()[0]
            .fix
            .clone()
    };
    assert!(
        matches!(fix(now), crate::mergequeue::behind::Fix::Going(_)),
        "inside the grace its branch may still be on its way"
    );
    let late = fix(now + crate::mergequeue::behind::FIXER_GRACE_MS + 1_000);
    assert_eq!(late.key(), "gave-up:s-fixer", "{late:?}");
    assert!(
        late.words().contains("without putting a branch up"),
        "{late:?}"
    );
}

/// A fixer with no run record whose end the review pass wrote on the red tip's row is a stop,
/// and a re-gate that finds the same tip red again is a new notice.
#[test]
fn a_recorded_fixer_end_is_a_stop_and_a_regate_is_news() {
    let w = World::new("fixer-end");
    commit(&w.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&w.repo, "b", "b.txt");
    w.enqueue("b", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);
    reject_red_tip(&w, Some("s-fixer"));
    let first = |w: &World| {
        crate::mergequeue::behind::behind(&w.store(), Some(&w.key()), gate::now_ms()).unwrap()[0]
            .clone()
    };
    let going = first(&w);
    assert!(
        matches!(going.fix, crate::mergequeue::behind::Fix::Going(_)),
        "no run and no recorded end: still working"
    );

    let row = w
        .store()
        .review_rows(Some(&w.key()))
        .unwrap()
        .into_iter()
        .find(|r| r.kind == ReviewKind::Target)
        .unwrap();
    assert!(
        w.store()
            .move_review(
                &row.id,
                row.state,
                row.state,
                &Move::new("reviewer", "ended").set("failure", "the fixer `s-fixer` ended"),
                gate::now_ms(),
            )
            .unwrap()
    );
    let stopped = first(&w);
    assert_eq!(stopped.fix.key(), "gave-up:s-fixer", "{:?}", stopped.fix);
    assert!(crate::mergequeue::behind::told(&stopped, &[]).contains("fixes_red"));

    let mut h = stopped.health.clone();
    h.checked_ms += 1;
    w.store().set_target_health(&h, "test").unwrap();
    assert_ne!(first(&w).key(), stopped.key(), "the same red, gated again");
}

/// A queue's store is the shared file alone; the fixer's run is read from its own project's file.
#[test]
fn a_fixer_run_is_read_from_its_project_file() {
    use letibot_tokencore::store::{SessionRecord, SubagentRun, split};
    let dir = letibot_sessionlog::testing::scratch_root()
        .join(format!("behind-split-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ws = "/work/fixer-project";
    let key = letibot_tokencore::migrate_split::project_key(ws);
    let set = split::open_handle(&dir, &key, true).expect("the set");
    let session = |id: &str, workspace: &str, parent: Option<&str>| SessionRecord {
        id: id.into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "d".into(),
        workspace_root: workspace.into(),
        owner: "dead".into(),
        approvers: Vec::new(),
        role: None,
        parent_session_id: parent.map(Into::into),
    };
    set.put_session(&session("s-queue", ws, None)).unwrap();
    // A fixer works in its own worktree, whose key has no file: its run is in its parent's.
    set.put_session(&session(
        "s-fixer",
        "/work/fixer-project/worktrees/fix",
        Some("s-queue"),
    ))
    .unwrap();
    set.put_session(&session(
        "s-unrecorded",
        "/work/fixer-project/worktrees/other",
        Some("s-queue"),
    ))
    .unwrap();
    set.put_subagent_run(&SubagentRun {
        child_id: "s-fixer".into(),
        parent_id: "s-queue".into(),
        state: "done".into(),
        prompt: "fix main".into(),
        spec_json: "{}".into(),
        instance: "test".into(),
        resumes: 0,
        outcome: None,
        later_answer: None,
        delivered: false,
        stopped_by: None,
        started_ms: 1,
        updated_ms: 1,
    })
    .unwrap();
    drop(set);
    let shared = Store::open(&dir.join("shared.db")).expect("the shared file");
    let run = crate::mergequeue::behind::fixer_run(&shared, "s-fixer").expect("no error");
    assert_eq!(run.map(|r| r.state), Some("done".to_string()));
    let none = crate::mergequeue::behind::fixer_run(&shared, "s-unrecorded").expect("no error");
    assert!(
        none.is_none(),
        "a fixer no file records is no answer, not an error"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ===== The review queue's upkeep =====

/// A reviewer has a deadline; attempts are counted; the third is a raise, not a fourth.
#[test]
fn a_reviewer_past_its_deadline_is_counted_and_the_third_is_raised() {
    let w = World::new("review-deadline");
    let (wt, base, head) = branch(&w.repo, "r", "r.txt");
    w.enqueue("r", &wt, &base, &head);
    let mut e = env(Arc::new(GreenGate), w.door.clone(), "a");
    Arc::get_mut(&mut e).unwrap().review_deadline_ms = 0;
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    for attempt in 1..=MAX_REVIEW_ATTEMPTS {
        run(&q, 1); // claimed (and, after the first, the expired one counted)
        let s = w.store();
        let r = s.review_row("r").unwrap().unwrap();
        if r.state == ReviewState::Reviewing {
            // A reviewer started, and never answers.
            s.move_review(
                "r",
                ReviewState::Reviewing,
                ReviewState::Reviewing,
                &Move::new("pool", "started").set("reviewer", format!("sub-{attempt}")),
                gate::now_ms(),
            )
            .unwrap();
            // The next pass reads the clock: the move has to be behind it by a millisecond.
            clock_past(gate::now_ms());
        }
    }
    run(&q, 1);
    let r = w.store().review_row("r").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Blocked, "{r:?}");
    assert_eq!(r.attempts, MAX_REVIEW_ATTEMPTS);
    assert!(
        !w.door.warnings("queue_blocked").is_empty(),
        "raised at high severity"
    );
    run(&q, 2);
    assert_eq!(
        w.store().review_row("r").unwrap().unwrap().state,
        ReviewState::Blocked,
        "and it stays blocked: no fourth reviewer"
    );
}

/// A claim nobody picks up is a reviewer that cannot start - raised, and with
/// a project's `merge_via_session` it is handed to the project's main session, once.
#[test]
fn a_review_nobody_starts_is_raised_and_handed_over_only_where_the_project_opted_in() {
    let w = World::new("no-start");
    let (wt, base, head) = branch(&w.repo, "n", "n.txt");
    w.enqueue("n", &wt, &base, &head);
    let mut e = env(Arc::new(GreenGate), w.door.clone(), "a");
    {
        let e = Arc::get_mut(&mut e).unwrap();
        e.reviewer_start_grace_ms = 0;
        e.settings = Arc::new(|_| {
            Ok(QueueSettings {
                merge_via_session: true,
                ..Default::default()
            })
        });
    }
    let store = w.store();
    store
        .acquire_queue_lease(&w.key(), &e.me, gate::now_ms(), LEASE_TTL_MS)
        .unwrap();
    let q = RepoQueue::new(store, w.repo.clone(), e);
    run(&q, 1);
    // The second batch of passes must read a later millisecond than the first.
    clock_past(gate::now_ms());
    run(&q, 3);
    let r = w.store().review_row("n").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Blocked, "{r:?}");
    assert!(
        r.evidence.starts_with(crate::mergequeue::HANDED_TO_PROJECT),
        "{}",
        r.evidence
    );
    assert_eq!(
        *w.door.projects.lock().unwrap(),
        vec!["s-n".to_string()],
        "the project was told once"
    );
    // And the project landing it by hand withdraws the row.
    sh(&w.repo, &["merge", "-q", "--ff-only", "agent/n"]);
    run(&q, 1);
    assert_eq!(
        w.store().review_row("n").unwrap().unwrap().state,
        ReviewState::Withdrawn
    );
}

/// A refusal does not outlive the commits that answered it.
#[test]
fn a_rejected_branch_that_moves_goes_back_to_review() {
    let w = World::new("rejected-moves");
    let (wt, base, head) = branch(&w.repo, "rj", "rj.txt");
    w.enqueue("rj", &wt, &base, &head);
    // The child that did the work is still there - the reviewer's complaints went back to it
    // and it is expected to answer them in its own tree, so the tree is not the sweep's to take
    // .
    w.door.live.lock().unwrap().push("s-rj".into());
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let s = w.store();
    s.move_review(
        "rj",
        ReviewState::Reviewing,
        ReviewState::Rejected,
        &Move::new("reviewer:sub-1", "no")
            .owned_by("test/a")
            .set("owner", "")
            .set("verdict", "reject")
            .set("reviewed_sha", head.clone()),
        gate::now_ms(),
    )
    .unwrap();
    run(&q, 1);
    assert_eq!(
        s.review_row("rj").unwrap().unwrap().state,
        ReviewState::Rejected
    );
    let newer = commit(&wt, "rj2.txt", "answered\n", "answer the review");
    run(&q, 1);
    let r = s.review_row("rj").unwrap().unwrap();
    assert!(
        matches!(r.state, ReviewState::Waiting | ReviewState::Reviewing),
        "{r:?}"
    );
    assert_eq!(r.head_sha, newer);
}

// ===== ONE tip: a target review is about the tip that is there now =====

/// Four red tips in a row leave ONE open review - and three withdrawn, each naming the tip that
/// replaced it. The morning this is against: four tips of one branch, four `red-main-<sha>` rows open
/// at once, each with its own reviewer and fix branch, for reds `main` had already left.
#[test]
fn four_red_tips_leave_one_open_row_and_three_superseded_by_the_tip_that_replaced_them() {
    let w = World::new("reds-supersede");
    let q = w.auto_worker(Arc::new(LocalGate), "a");
    let mut tips: Vec<String> = Vec::new();
    for n in 1..=4 {
        tips.push(commit(
            &w.repo,
            "broken",
            &format!("{n}\n"),
            &format!("tip {n}, still red"),
        ));
        run(&q, 1);
    }
    let s = w.store();
    let rows: Vec<_> = s
        .review_rows(Some(&w.key()))
        .unwrap()
        .into_iter()
        .filter(|r| r.kind == ReviewKind::Target)
        .collect();
    assert_eq!(rows.len(), 4, "one review per red tip: {rows:?}");
    let open: Vec<_> = rows.iter().filter(|r| r.state.is_open()).collect();
    assert_eq!(open.len(), 1, "one tip is open, not four: {open:?}");
    assert_eq!(
        open[0].head_sha, tips[3],
        "and it is the tip that is red now"
    );
    for r in rows.iter().filter(|r| !r.state.is_open()) {
        assert_eq!(r.state, ReviewState::Withdrawn, "{r:?}");
        let i = tips
            .iter()
            .position(|t| *t == r.head_sha)
            .expect("a tip this test made");
        let why = s
            .transitions("review", &r.id)
            .unwrap()
            .last()
            .expect("a transition")
            .why
            .clone();
        assert!(
            why.starts_with(&format!("superseded by {}", tips[i + 1])),
            "the row for tip {i} says which tip superseded it: {why}"
        );
    }
}

/// A green tip after a red leaves nothing open - the red row is withdrawn by the same rule
/// saying which tip replaced it (the reviewer of a tip nobody has is a reviewer wasted).
#[test]
fn a_green_tip_withdraws_the_red_rows_review_and_leaves_nothing_open() {
    let w = World::new("green-supersedes");
    let red = commit(&w.repo, "broken", "x\n", "a tip that breaks the gate");
    let q = w.auto_worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    assert_eq!(
        w.store()
            .target_health(&w.key(), "main")
            .unwrap()
            .unwrap()
            .state,
        HealthState::Red,
        "the fixture's tip really is red"
    );
    // `broken` goes, so the next tip is green.
    sh(&w.repo, &["rm", "-q", "broken"]);
    sh(&w.repo, &["commit", "-q", "-m", "the tip that fixes it"]);
    let green = w.tip();
    run(&q, 2);
    let s = w.store();
    assert_eq!(
        s.target_health(&w.key(), "main").unwrap().unwrap().state,
        HealthState::Green
    );
    let rows: Vec<_> = s
        .review_rows(Some(&w.key()))
        .unwrap()
        .into_iter()
        .filter(|r| r.kind == ReviewKind::Target)
        .collect();
    assert!(
        rows.iter().all(|r| !r.state.is_open()),
        "nothing is left open on a green target: {rows:?}"
    );
    let was = rows
        .iter()
        .find(|r| r.head_sha == red)
        .expect("the red tip's review");
    assert_eq!(was.state, ReviewState::Withdrawn, "{was:?}");
    let why = s
        .transitions("review", &was.id)
        .unwrap()
        .last()
        .unwrap()
        .why
        .clone();
    assert!(why.starts_with(&format!("superseded by {green}")), "{why}");
}

/// A `reviewing` row whose reviewer child is not alive goes back to `waiting` - the
/// operator's other report: after a daemon restart two rows stayed `reviewing` under
/// children that no longer existed.
#[test]
fn a_reviewing_row_whose_reviewer_is_not_alive_is_re_seated_on_the_next_pass() {
    let w = World::new("reviewer-gone");
    let (wt, base, head) = branch(&w.repo, "g", "g.txt");
    w.enqueue("g", &wt, &base, &head);
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let s = w.store();
    let claimed = s.review_row("g").unwrap().unwrap();
    assert_eq!(claimed.state, ReviewState::Reviewing, "{claimed:?}");
    // A reviewer was started on it, and its child is in no registry this daemon holds.
    assert!(
        s.move_review(
            "g",
            ReviewState::Reviewing,
            ReviewState::Reviewing,
            &Move::new("pool", "reviewer sub-1 started").set("reviewer", "sub-1"),
            gate::now_ms(),
        )
        .unwrap()
    );
    run(&q, 1);
    let r = s.review_row("g").unwrap().unwrap();
    assert_eq!(r.attempts, 1, "the attempt is counted: {r:?}");
    let why = s
        .transitions("review", "g")
        .unwrap()
        .into_iter()
        .rfind(|t| t.to_state == "waiting")
        .expect("the row was re-seated")
        .why;
    assert!(
        why.contains("sub-1") && why.contains("not alive"),
        "the transition says why: {why}"
    );

    // The negative half: a child the daemon DOES hold is left where it is, and costs no attempt.
    w.door.live.lock().unwrap().push("sub-1".into());
    assert!(
        s.move_review(
            "g",
            r.state,
            ReviewState::Reviewing,
            &Move::new("pool", "reviewer sub-1 started again")
                .set("owner", "test/a")
                .set("reviewer", "sub-1"),
            gate::now_ms(),
        )
        .unwrap()
    );
    run(&q, 1);
    let r = s.review_row("g").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Reviewing, "left under review: {r:?}");
    assert_eq!(r.attempts, 1, "a live child spends no attempt");

    // And a row an older build left `reviewing`, naming a reviewer `s-gatekeeper-sub-…` that no
    // daemon holds, is the same vanished child, re-seated with nothing to migrate.
    w.door.live.lock().unwrap().clear();
    assert!(
        s.move_review(
            "g",
            ReviewState::Reviewing,
            ReviewState::Reviewing,
            &Move::new("pool", "an old build's reviewer")
                .set("owner", "test/a")
                .set("reviewer", "s-gatekeeper-sub-1791759365511364772"),
            gate::now_ms(),
        )
        .unwrap()
    );
    run(&q, 1);
    // The worker's pass is a whole cycle: the re-seat puts the row back to `waiting` and the
    // same pass claims it again, so what proves the re-seat is the TRANSITION, not the row's
    // resting state. Two attempts: one for the live child that vanished, one for the old id's.
    let legacy = s.review_row("g").unwrap().unwrap();
    assert_eq!(
        legacy.attempts, 2,
        "an old id's vanished reviewer spends an attempt like any other: {legacy:?}"
    );
    let why = s
        .transitions("review", "g")
        .unwrap()
        .into_iter()
        .rfind(|t| t.to_state == "waiting")
        .expect("the row was re-seated again")
        .why;
    assert!(
        why.contains("s-gatekeeper-sub-1791759365511364772") && why.contains("not alive"),
        "and the same sentence, naming the old child: {why}"
    );
}

// ===== A reviewer whose verdict is waiting is not a dead reviewer =====

/// The review queue's session, as `Harness::serve_reviews` passes it to the pool: the host a
/// reviewer's desk entry is opened under.
const QUEUE_SESSION: &str = "s-gatekeeper";

/// A reviewers' host that starts nothing - every reviewer in this section is already at the desk
/// and what is under test is what the two loops make of the verdict it handed in.
struct NoReviewers;

impl TaskRunner for NoReviewers {
    fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
        Err("no reviewer is started in this test".into())
    }
    fn collect(&self, _handle: &str, _timeout: Duration) -> TaskStatus {
        TaskStatus::Running {
            note: None,
            child: None,
        }
    }
}

/// One pass of the reviewers' host - [`crate::mergequeue::review::serve`], over this fixture's store
/// and desk, exactly as `Harness::serve_reviews` runs it.
fn served(store: &Store, desk: &ReviewDesk, me: &str) -> crate::mergequeue::review::Served {
    let runner = NoReviewers;
    let events = |_: SessionEvent| {};
    let settings = |_: &Path| Ok(QueueSettings::default());
    let deliver = |_: &str, _: &str| Err("no session is live in this fixture".to_string());
    let pool = crate::mergequeue::review::Pool {
        reviewer_skills: &[],
        machines: crate::mergequeue::review::hosts::ReviewHosts::new(),
        reviewer_hosts: Some(vec!["local".to_string()]),
        store,
        runner: &runner,
        desk,
        host: QUEUE_SESSION,
        me,
        placement: ReviewerPlacement::Host,
        events: &events,
        warn: &|_: &str, e| events(e),
        deliver: &deliver,
        settings: &settings,
        live: &|_: &str| true,
        clones: std::env::temp_dir(),
        slots: &Vec::new,
        claude: None,
        layers: None,
    };
    crate::mergequeue::review::serve(&pool).expect("a pass of the reviewers' host")
}

/// A capacity wait is not an attempt, so a row under one carries its reason in `failure` with
/// `attempts` at zero - and the claim must not write *claimed for review at …* over it, which would leave the
/// pane with a row that has waited an hour and no reason on it at all.
#[test]
fn a_claimed_row_keeps_the_capacity_wait_it_was_under() {
    let w = World::new("claim-keeps-wait");
    let (wt, base, head) = branch(&w.repo, "waited", "w.txt");
    w.enqueue("waited", &wt, &base, &head);
    let s = w.store();
    let wait = format!(
        "{}: 4 of 4 VM slots are busy for `main`, so the review waits and no attempt is spent",
        crate::mergequeue::capacity::WAITING_FOR_SLOT
    );
    // The wait as the queue writes it: the clause leads, and the not-before time has passed.
    assert!(
        s.move_review(
            "waited",
            ReviewState::Waiting,
            ReviewState::Waiting,
            &Move::new("queue", wait.clone())
                .set("deadline_ms", gate::now_ms().saturating_sub(1))
                .set("failure", wait.clone()),
            gate::now_ms(),
        )
        .unwrap()
    );
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let r = s.review_row("waited").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Reviewing, "{r:?}");
    assert_eq!(r.attempts, 0, "a wait spends no attempt: {r:?}");
    assert!(
        r.evidence
            .contains(crate::mergequeue::capacity::WAITING_FOR_SLOT),
        "the claim keeps the reason it waited: {r:?}"
    );
}

/// A reviewer has started on `id` and handed its verdict in at the desk - the two acts that
/// belong to the child, and the state the queue's worker then has to read correctly. `tree`
/// is load-bearing, not decoration
fn a_reviewer_has_judged(
    store: &Store,
    desk: &ReviewDesk,
    id: &str,
    child: &str,
    branch: &str,
    tree: &Path,
) {
    assert!(
        store
            .move_review(
                id,
                ReviewState::Reviewing,
                ReviewState::Reviewing,
                &Move::new("pool", format!("reviewer {child} started")).set("reviewer", child),
                gate::now_ms(),
            )
            .unwrap(),
        "the fixture must be able to put a reviewer on the claimed row"
    );
    desk.opened(
        QUEUE_SESSION,
        child,
        id,
        ReviewRequest {
            brief: "do the work".into(),
            branch: branch.into(),
            base_sha: "base".into(),
            cut_from: String::new(),
            head_sha: String::new(),
            cwd: tree.display().to_string(),
            test_changes: letibot_tools::gatekeeper::TestChanges::default(),
        },
    );
    desk.submit(
        child,
        Submission {
            decision: Decision::Accept,
            reasons: vec!["the change does what the brief asked".into()],
            looked_at: LookedAt {
                files: vec!["vw.txt".into()],
                commands: vec!["git diff base...HEAD".into()],
            },
            test_verdicts: Vec::new(),
        },
    )
    .expect("the reviewer's verdict is taken at the desk");
}

/// A reviewer whose verdict is waiting at the desk is not `gone`: its last act is handing the
/// verdict in and ending its turn, and a session whose turn has ended is not live.
#[test]
fn a_verdict_waiting_at_the_desk_is_not_a_dead_reviewer() {
    let w = World::new("verdict-waiting");
    let (wt, base, head) = branch(&w.repo, "vw", "vw.txt");
    w.enqueue("vw", &wt, &base, &head);
    let desk = Arc::new(ReviewDesk::new());
    let q = w.worker_holding(
        Arc::new(GreenGate),
        "a",
        QueueSettings::default(),
        Some(desk.clone()),
    );
    run(&q, 1);
    let s = w.store();
    assert_eq!(
        s.review_row("vw").unwrap().unwrap().state,
        ReviewState::Reviewing,
        "claimed by this worker"
    );
    a_reviewer_has_judged(&s, &desk, "vw", "sub-1", "agent/vw", &wt);
    assert!(
        w.door.live.lock().unwrap().is_empty(),
        "and its session is gone, as a reviewer's is the moment its turn ends"
    );

    // The worker's pass. The row is judged, so it is not the worker's to re-seat: no attempt
    // no cleared reviewer, and no `waiting` transition at all.
    run(&q, 1);
    let r = s.review_row("vw").unwrap().unwrap();
    assert_eq!(
        r.state,
        ReviewState::Reviewing,
        "left under its reviewer: {r:?}"
    );
    assert_eq!(
        r.attempts, 0,
        "a review that succeeded spends no attempt: {r:?}"
    );
    assert_eq!(r.reviewer.as_deref(), Some("sub-1"), "{r:?}");
    assert!(
        s.transitions("review", "vw")
            .unwrap()
            .iter()
            .all(|t| t.to_state != "waiting" || t.from_state.is_none()),
        "nothing was re-seated: {:?}",
        s.transitions("review", "vw").unwrap()
    );

    // The reviewers' host's pass - the same desk, one loop later: the verdict is taken and the
    // row is `approved` at the head the claim read.
    served(&s, &desk, "test/a");
    let r = s.review_row("vw").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Approved, "the verdict landed: {r:?}");
    assert_eq!(r.reviewed_sha.as_deref(), Some(head.as_str()), "{r:?}");
    assert_eq!(r.verdict_by.as_deref(), Some("reviewer:sub-1"), "{r:?}");
    assert_eq!(
        r.attempts, 0,
        "and it is still the same review, not a retry"
    );
    assert!(
        !s.merge_rows(Some(&w.key())).unwrap().is_empty(),
        "an accept puts the branch in the merge queue"
    );
}

/// A verdict handed in AT the deadline is still a verdict - the `late` half of the same rule
/// a reviewer that ran past its deadline and handed its judgement in is stopped by nobody, because
/// there is nothing left to stop it for.
#[test]
fn a_verdict_waiting_at_the_deadline_is_not_a_stopped_reviewer() {
    let w = World::new("verdict-at-deadline");
    let (wt, base, head) = branch(&w.repo, "vd", "vd.txt");
    w.enqueue("vd", &wt, &base, &head);
    let desk = Arc::new(ReviewDesk::new());
    let q = w.worker_holding(
        Arc::new(GreenGate),
        "a",
        QueueSettings::default(),
        Some(desk.clone()),
    );
    run(&q, 1);
    let s = w.store();
    a_reviewer_has_judged(&s, &desk, "vd", "sub-1", "agent/vd", &wt);
    // Alive and past its deadline: only the deadline is true, so this is the `late` branch and
    // not the `gone` one. Its reviewer is held here so the two cannot be confused.
    w.door.live.lock().unwrap().push("sub-1".into());
    assert!(
        s.move_review(
            "vd",
            ReviewState::Reviewing,
            ReviewState::Reviewing,
            &Move::new("pool", "still at it when the hour ran out").set("deadline_ms", 1u64),
            gate::now_ms(),
        )
        .unwrap()
    );

    run(&q, 1);
    let r = s.review_row("vd").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Reviewing, "not stopped: {r:?}");
    assert_eq!(r.attempts, 0, "and not counted: {r:?}");
    assert_eq!(r.reviewer.as_deref(), Some("sub-1"), "{r:?}");

    served(&s, &desk, "test/a");
    let r = s.review_row("vd").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Approved, "{r:?}");
    assert_eq!(r.reviewed_sha.as_deref(), Some(head.as_str()));
}

/// A reviewer that died with nothing at the desk is re-seated and counted, exactly as before - the
/// other half of the rule, and why the desk is PEEKED and not believed: an open review with no verdict
/// in it is not a judgement.
#[test]
fn a_reviewer_that_died_without_handing_a_verdict_in_is_still_re_seated() {
    let w = World::new("reviewer-gone-no-verdict");
    let (wt, base, head) = branch(&w.repo, "gn", "gn.txt");
    w.enqueue("gn", &wt, &base, &head);
    let desk = Arc::new(ReviewDesk::new());
    let q = w.worker_holding(
        Arc::new(GreenGate),
        "a",
        QueueSettings::default(),
        Some(desk.clone()),
    );
    run(&q, 1);
    let s = w.store();
    // The desk KNOWS this child - the queue's session opened a review on it - and nothing has been
    // handed in: the reviewer died with its judgement unwritten. Its tree is the branch's worktree
    // as a host reviewer's is the checkout it was given.
    desk.opened(
        QUEUE_SESSION,
        "sub-1",
        "gn",
        ReviewRequest {
            brief: "do the work".into(),
            branch: "agent/gn".into(),
            base_sha: "base".into(),
            cut_from: String::new(),
            head_sha: String::new(),
            cwd: wt.display().to_string(),
            test_changes: letibot_tools::gatekeeper::TestChanges::default(),
        },
    );
    assert!(!desk.verdict_waiting("sub-1"), "nothing was handed in");
    assert!(
        s.move_review(
            "gn",
            ReviewState::Reviewing,
            ReviewState::Reviewing,
            &Move::new("pool", "reviewer sub-1 started").set("reviewer", "sub-1"),
            gate::now_ms(),
        )
        .unwrap()
    );

    run(&q, 1);
    let r = s.review_row("gn").unwrap().unwrap();
    assert_eq!(r.attempts, 1, "the attempt is counted: {r:?}");
    let why = s
        .transitions("review", "gn")
        .unwrap()
        .into_iter()
        .rfind(|t| t.to_state == "waiting")
        .expect("the row was re-seated")
        .why;
    assert!(
        why.contains("sub-1") && why.contains("not alive"),
        "and the sentence is the honest one: {why}"
    );
}

// ===== The reviewer is alive while it is OPENING =====

/// A model endpoint that says how big its window is, when the test says it may.
struct HeldProps {
    url: String,
    state: Arc<(Mutex<PropsState>, std::sync::Condvar)>,
}

#[derive(Default)]
struct PropsState {
    /// How many asks have arrived - the proof that a child is inside its open.
    asked: usize,
    /// Set by [`HeldProps::release`]: this ask, and every later one, is answered.
    released: bool,
}

impl HeldProps {
    fn hold() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a loopback port");
        let url = format!(
            "127.0.0.1:{}",
            listener.local_addr().expect("a bound port").port()
        );
        let state: Arc<(Mutex<PropsState>, std::sync::Condvar)> = Default::default();
        let shared = state.clone();
        std::thread::Builder::new()
            .name("held-props".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut stream) = conn else { return };
                    // Read the request head so the client's write completes. What it says does not
                    // matter: every ask wants the same one number.
                    let mut buf = [0u8; 2048];
                    let _ = std::io::Read::read(&mut stream, &mut buf);
                    let (lock, cv) = &*shared;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    g.asked += 1;
                    cv.notify_all();
                    while !g.released {
                        g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                    drop(g);
                    const BODY: &str = "{\"default_generation_settings\":{\"n_ctx\":4096}}";
                    let _ = std::io::Write::write_all(
                        &mut stream,
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{BODY}",
                            BODY.len()
                        )
                        .as_bytes(),
                    );
                    let _ = std::io::Write::flush(&mut stream);
                }
            })
            .expect("the props thread");
        Self { url, state }
    }

    fn url(&self) -> &str {
        &self.url
    }

    /// Block until a spawn has asked, or give up: *a child is opening, and it is in there now*.
    fn wait_for_ask(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.state;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + timeout;
        while g.asked == 0 {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            let (next, _) = cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner());
            g = next;
        }
        true
    }

    fn release(&self) {
        let (lock, cv) = &*self.state;
        lock.lock().unwrap_or_else(|e| e.into_inner()).released = true;
        cv.notify_all();
    }
}

impl Drop for HeldProps {
    fn drop(&mut self) {
        // A held connection would otherwise sit in `served_ctx`'s 180 s read timeout.
        self.release();
    }
}

/// A reviewer that is still OPENING is alive; one that ends without a verdict still is not.
/// Otherwise every review would be re-seated seconds after it started and blocked in one pass.
#[test]
fn a_reviewer_that_is_still_opening_is_not_re_seated_and_one_that_ends_is() {
    let dir = TempDir::new("reviewer-opening");
    let repo = repo(&dir.0);
    let (wt, base, head) = branch(&repo, "opening", "opening.txt");
    let db = dir.0.join("sessions.db");
    let props = HeldProps::hold();

    let mut cfg = crate::config::Config::for_this_box(&repo);
    // The byte vocabulary, so this test needs no GGUF: a reviewer's liveness has nothing to do with
    // a model file - and it is why the child's first turn is refused the moment it opens, which makes
    // *the child ended without a verdict* an event rather than a wait.
    cfg.vocab_gguf = None;
    cfg.store = Some(db.clone());
    cfg.session_id = "s-reviewer-opening".into();
    // An unseen project is `automode` now, which needs an authorisation oracle: this fixture is
    // about a reviewer's liveness, so it stands where it always did.
    cfg.mode = letibot_tools::mode::Mode::ALWAYS_ASK;
    // The reviewer's clone goes in this fixture's own directory - a sweep refuses any directory
    // not named `CLONES_DIR`, and a test must never write into (or sweep) the box's own.
    cfg.review_clones = Some(dir.0.join(crate::mergequeue::review::CLONES_DIR));
    // A loopback endpoint of ours: never the box's model server.
    cfg.endpoint = letibot_turn::Endpoint::parse(props.url()).expect("a loopback endpoint");
    cfg.http_retries = 0;
    cfg.context_window = Some(4096);
    cfg.permission = Vec::new();
    cfg.web_search = None;
    // A fixture must open on a box with no namespaces - the reviewer child is seated
    // `gatekeeper`, which wants a confined backend where there is one, and nothing here asserts a
    // boundary.
    cfg.unconfined = true;

    let registry = letibot_sessionlog::registry::Registry::new();
    registry
        .create(&cfg.session_id, "", crate::sessions::Sessions::wiring(&cfg))
        .expect("the daemon's own session registers");
    let parts = crate::harness::Parts::load(&cfg).expect("the byte vocabulary needs no file");
    *parts.mode_store.write().expect("the mode store") = crate::modes::ModeStore::default();
    let mut sessions = crate::sessions::Sessions::open_first(&parts, cfg.clone(), registry.clone())
        .expect("the daemon's own session opens");
    sessions
        .ensure_gatekeeper()
        .expect("the review queue's session opens");

    // The row, and the lease that lets this daemon claim it.
    let me = crate::mergequeue::lease::this_daemon().clone();
    let key = repo.display().to_string();
    let s = Store::open(&db).expect("the store opens");
    assert!(matches!(
        s.acquire_queue_lease(&key, &me, gate::now_ms(), LEASE_TTL_MS)
            .expect("the lease"),
        LeaseOutcome::Held { .. }
    ));
    s.enqueue_review(
        &NewReview {
            id: "opening".into(),
            repository: key.clone(),
            target: "main".into(),
            kind: ReviewKind::Branch,
            session_id: "s-opening".into(),
            branch: "agent/opening".into(),
            worktree: Some(wt.display().to_string()),
            base_sha: base,
            head_sha: head,
            brief: "read this branch".into(),
            priority: MergePriority::Subagent,
            fixes: None,
            evidence: "enqueued".into(),
        },
        "test",
        gate::now_ms(),
    )
    .expect("the review row");

    let env = Arc::new(QueueEnv {
        me: me.clone(),
        gate: Arc::new(GreenGate),
        // The daemon's own door, not a test double - the question this test is about is the
        // registry the spawn announces into, and a door that answers from a list would answer it
        // whichever way it was written.
        door: Arc::new(crate::mergequeue::RegistryDoor {
            registry: registry.clone(),
            store_path: db.clone(),
        }),
        // Nothing here starts a reviewer through the desk; the queue is asked about a row whose
        // child this daemon holds, and no verdict is waiting at any desk.
        desk: None,
        settings: Arc::new(|_| Ok(QueueSettings::default())),
        landing_root: test_landing_root(),
        gate_deadline: Duration::from_secs(60),
        gate_setup_deadline: gate::GATE_SETUP_DEADLINE,
        gate_lock: None,
        review_deadline_ms: REVIEW_DEADLINE_MS,
        reviewer_start_grace_ms: REVIEWER_START_GRACE_MS,
        reviewers_at_once: None,
        hosts: crate::mergequeue::review::hosts::ReviewHosts::new(),
        reviewer_hosts: Some(vec!["local".to_string()]),
        claude: None,
        idle: Duration::from_millis(50),
    });
    let q = RepoQueue::new(
        // The process's ONE connection, the same one `s` above holds: a daemon's queue shares its
        // store with its sessions, and `Store::open` is what makes that one descriptor.
        Store::open(&db).expect("the store opens"),
        repo.clone(),
        env,
    );

    // Claimed by the queue's pass, which rings the review queue's session.
    run(&q, 1);
    let claimed = s.review_row("opening").expect("the row").expect("a row");
    assert_eq!(claimed.state, ReviewState::Reviewing, "{claimed:?}");
    assert!(claimed.reviewer.is_none(), "{claimed:?}");

    // The reviewer itself, started by that session through the real runner.
    assert_eq!(sessions.serve_reviews(), 1, "one reviewer is started");
    let row = s.review_row("opening").expect("the row").expect("a row");
    let reviewer = row.reviewer.clone().expect("the row names its reviewer");
    assert!(
        reviewer.starts_with(&format!("{}-sub-", sessions.review_session())),
        "the reviewer is a child of this daemon's review session: {reviewer}"
    );
    assert_eq!(row.attempts, 0, "{row:?}");

    // Provably inside its open: it has asked for its window and has not been answered. The
    // handle exists, and the session it names does not.
    assert!(
        props.wait_for_ask(Duration::from_secs(30)),
        "the reviewer never asked its endpoint for a window, so it never started opening"
    );
    assert!(
        registry.get(&reviewer).is_none(),
        "the session does not exist yet — this is the window"
    );

    // Supervisor passes while it is opening: the operator's three attempts were exactly this, a
    // pass every couple of seconds against a child that had not finished opening.
    run(&q, 3);
    let still = s.review_row("opening").expect("the row").expect("a row");
    assert_eq!(
        still.state,
        ReviewState::Reviewing,
        "a reviewer that is opening is still a reviewer: {still:?}"
    );
    assert_eq!(
        still.reviewer.as_deref(),
        Some(reviewer.as_str()),
        "the same reviewer, not a second one: {still:?}"
    );
    assert_eq!(
        still.attempts, 0,
        "a reviewer that is opening spends no attempt: {still:?}"
    );

    // Let it finish opening. It has no model to turn to, so its first turn is refused and the child
    // ENDS - without a verdict, which is the one case this rule must still re-seat.
    props.release();
    let mut after = None;
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || {
            sessions.serve_reviews();
            let now = s.review_row("opening").expect("the row").expect("a row");
            if now.state == ReviewState::Waiting {
                after = Some(now);
                return true;
            }
            false
        }),
        "a reviewer that ended without a verdict is re-seated"
    );
    let after = after.expect("a reviewer that ended without a verdict is re-seated");
    assert_eq!(after.attempts, 1, "the attempt is counted: {after:?}");
    assert!(after.reviewer.is_none(), "{after:?}");
    let why = s
        .transitions("review", "opening")
        .expect("the history")
        .into_iter()
        .rfind(|t| t.to_state == "waiting")
        .expect("the re-seat is in the history")
        .why;
    assert!(
        why.contains(&reviewer),
        "the transition names the reviewer that ended: {why}"
    );
    // The row can turn before the child's thread has dropped its registry entry.
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || !registry.opening(&reviewer)
            && registry.get(&reviewer).is_none()),
        "and the ended child is no longer alive: {reviewer}"
    );
}

/// A fix branch opened for a tip the target has moved past is withdrawn, and its empty tree and
/// branch go with it - the queue opened four of these in one morning, each with a worktree and a
/// fixer child, and every one ended empty.
#[test]
fn a_superseded_fix_branch_is_withdrawn_and_its_empty_tree_removed() {
    let w = World::new("fix-superseded");
    let red = commit(&w.repo, "broken", "x\n", "a commit that breaks the gate");
    let (branch_name, wt) = a_fix_tree(&w, &red, "0123abcd");
    fix_branch(&w, "fixer-1", &branch_name, &wt, &red);
    // `main` moves: the tip the fix was cut from is not the target's any more.
    let tip = commit(&w.repo, "broken", "y\n", "the tip after it");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let s = w.store();
    let r = s.review_row("fixer-1").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Withdrawn, "{r:?}");
    let why = s
        .transitions("review", "fixer-1")
        .unwrap()
        .last()
        .unwrap()
        .why
        .clone();
    assert!(why.starts_with(&format!("superseded by {tip}")), "{why}");
    assert!(
        !wt.exists(),
        "the tree of a fix that carries nothing is removed: {}",
        wt.display()
    );
    assert_eq!(
        git::branch_head(&w.repo, &branch_name),
        None,
        "and so is the branch"
    );
}

/// …but a fix that carries a commit of its own keeps its tree, and a person is told where it
/// is - `main` moving past a tip does not make the fixer's work wrong, only unlandable.
#[test]
fn a_superseded_fix_branch_that_carries_work_keeps_its_tree_and_says_so() {
    let w = World::new("fix-carries");
    let red = commit(&w.repo, "broken", "x\n", "a commit that breaks the gate");
    let (wt, base, head) = branch(&w.repo, "fixx", "f.txt");
    assert_eq!(base, red, "cut from the red tip");
    let branch_name = "agent/fixx".to_string();
    fix_branch(&w, "fixer-2", &branch_name, &wt, &red);
    let tip = commit(&w.repo, "broken", "y\n", "the tip after it");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let s = w.store();
    let r = s.review_row("fixer-2").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Withdrawn, "{r:?}");
    assert!(wt.exists(), "the tree holds the fixer's commit");
    assert_eq!(git::branch_head(&w.repo, &branch_name), Some(head));
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("carries 1 commit") && said[0].contains("agent/fixx"),
        "{}",
        said[0]
    );
    assert!(said[0].contains(&tip), "and it names the tip that did it");
}

/// A superseded fix whose session is still live keeps its tree too : nothing is
/// removed from under a session that is still working in it.
#[test]
fn a_superseded_fix_branch_whose_session_is_live_keeps_its_tree() {
    let w = World::new("fix-live");
    let red = commit(&w.repo, "broken", "x\n", "a commit that breaks the gate");
    let (branch_name, wt) = a_fix_tree(&w, &red, "abcd0123");
    fix_branch(&w, "fixer-3", &branch_name, &wt, &red);
    w.door.live.lock().unwrap().push("s-fixer-3".into());
    commit(&w.repo, "broken", "y\n", "the tip after it");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let r = w.store().review_row("fixer-3").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Withdrawn, "{r:?}");
    assert!(wt.exists(), "a live session's tree is not removed");
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("still live"), "{}", said[0]);
}

/// The queue's registry sees only this daemon's sessions, so a tree another daemon or a build
/// works in looks free to it: the retire itself asks whether anything has its cwd there.
#[test]
fn a_superseded_fix_branch_with_a_foreign_process_in_its_tree_keeps_it() {
    let w = World::new("fix-foreign");
    let red = commit(&w.repo, "broken", "x\n", "a commit that breaks the gate");
    let (branch_name, wt) = a_fix_tree(&w, &red, "cdef0123");
    fix_branch(&w, "fixer-4", &branch_name, &wt, &red);
    let _pid = a_process_in(&w, &wt, "sleep");
    commit(&w.repo, "broken", "y\n", "the tip after it");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let r = w.store().review_row("fixer-4").unwrap().unwrap();
    let there = wt.exists();
    assert_eq!(r.state, ReviewState::Withdrawn, "{r:?}");
    assert!(there, "a tree with a process in it is not removed");
    assert!(git::branch_head(&w.repo, &branch_name).is_some());
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("has its cwd in it"), "{}", said[0]);
}

/// A worktree on a fresh branch cut from `at`, with nothing committed on it - what a fixer's tree
/// is between the spawn and its first commit.
fn a_fix_tree(w: &World, at: &str, short: &str) -> (String, PathBuf) {
    let branch = format!("agent/fix-main-{short}");
    let wt = w.dir.0.join(format!("wt-fix-{short}"));
    sh(
        &w.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            &wt.to_string_lossy(),
            at,
        ],
    );
    (branch, wt)
}

/// The review row a fixer's finished branch gets (`enqueue_finished`), carrying the red tip it was
/// opened for - the fact that makes it a fix and the only branch a red target lands.
fn fix_branch(w: &World, id: &str, branch: &str, wt: &Path, red: &str) {
    w.store()
        .enqueue_review(
            &NewReview {
                id: id.into(),
                repository: w.key(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: format!("s-{id}"),
                branch: branch.into(),
                worktree: Some(wt.display().to_string()),
                base_sha: red.into(),
                head_sha: git::branch_head(&w.repo, branch).unwrap_or_else(|| red.into()),
                brief: "fix main".into(),
                priority: MergePriority::Urgent,
                fixes: Some(red.into()),
                evidence: format!("put up for review onto `main` — it fixes the red tip {red}"),
            },
            "test",
            gate::now_ms(),
        )
        .unwrap();
}

/// Recovery after a lease changes hands - a row the gone owner was gating goes back in line
/// the new owner lands it (requirement 1). And the old owner, still running, finds out at its
/// next heartbeat and stops.
#[test]
fn a_new_lease_holder_recovers_what_the_old_one_held_and_the_old_one_stops() {
    let w = World::new("takeover");
    let (wt, base, head) = branch(&w.repo, "t", "t.txt");
    w.enqueue("t", &wt, &base, &head);
    let old = w.worker(Arc::new(GreenGate), "old");
    run(&old, 1);
    let m = w.accept("t", "test/old");
    let s = w.store();
    // The old owner took the row and died mid-gate.
    s.move_merge(
        &m,
        MergeState::Queued,
        MergeState::Gating,
        &Move::new("test/old", "taken").set("owner", "test/old"),
        gate::now_ms(),
    )
    .unwrap();
    // Its heartbeat stops; a new daemon takes the lease after it expires.
    let new = me("new");
    let later = gate::now_ms() + LEASE_TTL_MS + 1;
    let LeaseOutcome::Held { previous } = s
        .acquire_queue_lease(&w.key(), &new, later, LEASE_TTL_MS)
        .unwrap()
    else {
        panic!("an expired lease is taken over");
    };
    assert_eq!(previous.unwrap().owner, "test/old");
    assert_eq!(
        s.recover_queue(&w.key(), &new.owner, later, 60_000)
            .unwrap(),
        1,
        "the gating row the old owner held"
    );
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(Arc::new(GreenGate), w.door.clone(), "new"),
    );
    let stop = AtomicBool::new(false);
    assert_eq!(
        old.pass(&stop).unwrap(),
        Pass::LostLease,
        "the old owner stops"
    );
    run(&q, 3);
    assert_eq!(s.merge_row(&m).unwrap().unwrap().state, MergeState::Landed);
}

/// A store error is weather - retried with backoff, said once, never the end of a thread
/// .
#[test]
fn the_retry_wait_doubles_and_is_capped() {
    use crate::mergequeue::{STORE_RETRY_CAP, STORE_RETRY_FIRST, store_retry_wait};
    assert_eq!(store_retry_wait(1), STORE_RETRY_FIRST);
    assert_eq!(store_retry_wait(2), STORE_RETRY_FIRST * 2);
    assert_eq!(store_retry_wait(40), STORE_RETRY_CAP);
}

/// The retry driven through the worker itself: a store that will not open is waited out and tried
/// again, and the pass after it runs - the thread survives the error rather than returning on it.
#[test]
fn a_store_that_will_not_open_is_waited_out_and_the_worker_goes_on() {
    let w = World::new("store-weather");
    let late = w.dir.0.join("late");
    let db = late.join("sessions.db");
    // The directory appearing between two attempts is the store coming back; the door is the only
    // thing that runs in that window, and it hears about the attempt after the wait.
    let made = late.clone();
    *w.door.hook.lock().unwrap() = Some(Arc::new(move |e: &SessionEvent| {
        if let SessionEvent::Warning { code, .. } = e
            && code == "merge_queue_store_error"
        {
            std::fs::create_dir_all(&made).unwrap();
        }
    }));
    let env = env(Arc::new(GreenGate), w.door.clone(), "weather");
    let repo = w.repo.clone();
    let worked = std::thread::spawn(move || {
        let stop = AtomicBool::new(false);
        work(db, repo, env, &stop);
    });
    // It ends by itself: with no lease of this repository it serves one pass and gives up.
    worked
        .join()
        .expect("the worker returns after a store error");
    let said = w.door.warnings("merge_queue_store_error");
    assert_eq!(said.len(), 1, "one outage, one line: {said:?}");
    assert!(said[0].contains("opening the store"), "{}", said[0]);
    assert!(
        late.join("sessions.db").is_file(),
        "the second attempt opened the store"
    );
    assert_eq!(
        w.door.warnings("queue_lease_lost").len(),
        1,
        "and went on to serve a pass, which found no lease of this repository to beat"
    );
}

/// A run of store errors is said once per reason and ended out loud once, with the count that
/// happened - the words a person reads, and the state the next wait is computed from.
#[test]
fn a_store_error_is_said_once_per_reason_and_the_recovery_once() {
    use crate::mergequeue::{STORE_RETRY_FIRST, StoreTrouble};
    let door = Arc::new(Door::default());
    let mut trouble = StoreTrouble::default();
    let locked = StoreError::Refused("database is locked".into());
    // Two failures of ONE reason: one line, and the wait doubling behind it.
    assert_eq!(
        trouble.failed("serving the queues", &locked, &*door),
        STORE_RETRY_FIRST
    );
    assert_eq!(
        trouble.failed("serving the queues", &locked, &*door),
        STORE_RETRY_FIRST * 2
    );
    assert_eq!(door.warnings("merge_queue_store_error").len(), 1);
    // A different reason is a different outage, and is said.
    trouble.failed(
        "serving the queues",
        &StoreError::Corrupt("a row that is not a row".into()),
        &*door,
    );
    let said = door.warnings("merge_queue_store_error");
    assert_eq!(said.len(), 2, "a new reason is a new line: {said:?}");
    assert!(said[1].contains("not a row"), "{}", said[1]);
    // Serving again ends the run out loud, naming how many attempts it took.
    trouble.passed(&*door);
    let recovered = door.warnings("merge_queue_recovered");
    assert_eq!(recovered.len(), 1);
    assert!(
        recovered[0].contains("after 3 failed attempt"),
        "{}",
        recovered[0]
    );
    // And the count starts over, so the next error waits the first wait rather than the cap.
    assert_eq!(
        trouble.failed("serving the queues", &locked, &*door),
        STORE_RETRY_FIRST
    );
}

// ===== The supervisor =====

/// The service, as a daemon runs it: it finds the repository its workspace is in, claims the
/// lease, serves both queues on its own threads, resolves a row carried over from v23, and on
/// stop joins its workers and releases the lease (the v23 thread was detached and never joined).
#[test]
fn the_service_serves_the_queues_and_stops() {
    let w = World::new("service");
    let (wt, base, head) = branch(&w.repo, "svc", "svc.txt");
    w.enqueue("svc", &wt, &base, &head);
    // A carried-over v23 row: no repository yet, only its worktree.
    let (wt2, base2, head2) = branch(&w.repo, "carried", "c.txt");
    w.store()
        .enqueue_review(
            &NewReview {
                id: "carried".into(),
                repository: String::new(),
                target: String::new(),
                kind: ReviewKind::Branch,
                session_id: "s-old".into(),
                branch: "agent/carried".into(),
                worktree: Some(wt2.display().to_string()),
                base_sha: base2,
                head_sha: String::new(),
                brief: "old".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: "carried forward".into(),
            },
            "migration v24",
            gate::now_ms(),
        )
        .unwrap();
    let door = w.door.clone();
    // Serving is assigned, never discovered: `serve = ["."]` assigns the repository the
    // workspace is in.
    let e = env_with(
        Arc::new(GreenGate),
        door.clone(),
        "svc",
        QueueSettings {
            serve: vec![PathBuf::from(".")],
            ..Default::default()
        },
    );
    let me = e.me.owner.clone();
    let service = QueueService {
        store_path: w.db.clone(),
        workspace: w.repo.clone(),
        env: e,
        not_target_said: Default::default(),
        holder_said: Default::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let h = std::thread::spawn({
        let stop = stop.clone();
        move || service.run(&stop)
    });
    let s = w.store();
    // A hang breaker per step, sized to the store's own budget: one call on a loaded disk can
    // stall for seconds, and the claim and the landing are each several calls.
    assert!(
        crate::testing::wait_until(letibot_tokencore::store::BUSY_RETRY_TOTAL, || s
            .review_row("svc")
            .unwrap()
            .unwrap()
            .state
            == ReviewState::Reviewing),
        "never claimed"
    );
    let carried = s.review_row("carried").unwrap().unwrap();
    assert_eq!(carried.repository, w.key(), "the carried row was resolved");
    assert_eq!(carried.head_sha, head2);
    assert_eq!(carried.target, "main");
    let m = w.accept("svc", &me);
    assert!(
        crate::testing::wait_until(letibot_tokencore::store::BUSY_RETRY_TOTAL, || s
            .merge_row(&m)
            .unwrap()
            .unwrap()
            .state
            == MergeState::Landed),
        "never landed"
    );
    assert!(s.queue_leases().unwrap().iter().any(|l| l.owner == me));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    h.join().unwrap();
    assert!(
        s.queue_leases().unwrap().iter().all(|l| l.owner != me),
        "the lease is released on stop"
    );
    let _ = head;
}

// ===== Who serves a repository, and who hears its alerts =====

/// A gate whose step is killed at the gate's cap - the words the local gate says, with real
/// numbers.
struct KilledAtCapGate;

impl GateRunner for KilledAtCapGate {
    fn run(&self, _wt: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
        GateRun {
            steps: steps
                .iter()
                .map(|s| letibot_tokencore::store::MergeGateStep {
                    command: s.clone(),
                    outcome: letibot_tokencore::store::MergeGateOutcome::Killed,
                    output:
                        "warning: `letibot-tui` (lib test) generated 17 warnings\n[gate memory: \
                             peak 24.1 GiB of a 24.9 GiB cap]"
                            .into(),
                    started_ms: gate::now_ms(),
                    elapsed_ms: 74_332,
                })
                .collect(),
            verdict: GateVerdict::Infra(gate::killed_at_cap_words(
                &steps[0],
                "peak 24.1 GiB of a 24.9 GiB cap",
                "it died with its peak within 5% of the cap",
                128,
            )),
        }
    }
}

/// A tip killed at its cap is not re-gated at once by every daemon that takes the queue: the
/// wait doubles per kill, and the kill is said once per tip, not once per re-gate.
#[test]
fn a_tip_killed_at_its_cap_backs_off_before_a_daemon_regates_it() {
    let w = World::new("killedbackoff");
    let q = w.auto_worker(Arc::new(KilledAtCapGate), "a");
    run(&q, 1);
    assert_eq!(
        w.store()
            .target_health(&w.key(), "main")
            .unwrap()
            .unwrap()
            .state,
        HealthState::Blocked
    );
    assert!(
        crate::mergequeue::verbs::regate_at_start(
            &w.store(),
            &w.key(),
            "test/b",
            &QueueSettings::default(),
            gate::now_ms(),
        )
        .unwrap()
        .regated
        .is_empty(),
        "killed a moment ago: it waits"
    );
    assert_eq!(
        crate::mergequeue::verbs::killed_backoff_ms(1),
        15 * 60 * 1000
    );
    assert_eq!(
        crate::mergequeue::verbs::killed_backoff_ms(2),
        30 * 60 * 1000
    );
    assert_eq!(
        crate::mergequeue::verbs::killed_backoff_ms(40),
        8 * 60 * 60 * 1000
    );
    // `/queue regate` is the operator's way past the wait; killed again, it is not said again.
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    run(&q, 1);
    assert_eq!(w.door.warnings("gate_killed").len(), 1);
    let key = killed_key(&w.key(), "main", &w.tip());
    assert_eq!(w.store().told(&key).unwrap().unwrap().count, 2);
}

/// A landing gate killed at its cap says it was killed, and names `restart`.
#[test]
fn a_landing_gate_killed_at_its_cap_says_so_and_names_restart() {
    let w = World::new("killedmerge");
    let (wt, base, head) = branch(&w.repo, "k", "k.txt");
    w.enqueue("k", &wt, &base, &head);
    let green = w.worker(Arc::new(GreenGate), "a");
    run(&green, 1);
    let m = w.accept("k", "test/a");
    let killed = {
        let env = env(Arc::new(KilledAtCapGate), w.door.clone(), "a");
        RepoQueue::new(w.store(), w.repo.clone(), env)
    };
    run(&killed, 1);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Blocked
    );
    let said = w.door.warnings("queue_blocked");
    let s = said.last().unwrap();
    assert!(s.contains("KILLED at its memory cap"), "{s}");
    assert!(s.contains(&format!("/queue restart {m}")), "{s}");
    assert!(!s.contains("could not run"), "{s}");
}

/// A target whose gate was killed at its memory cap is UNJUDGED, not red - `blocked`, nothing
/// lands, no red-tip review, no `target_red`; the project is rung with *cannot judge* and the hubs
/// are told `gate_killed`, naming the cap, the peak and `[memory] gate`.
#[test]
fn a_target_whose_gate_was_killed_at_its_cap_is_unjudged_not_red() {
    let w = World::new("killedcap");
    let q = w.auto_worker(Arc::new(KilledAtCapGate), "a");
    run(&q, 2);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Blocked, "{h:?}");
    assert!(h.evidence.starts_with(gate::GATE_KILLED), "{}", h.evidence);
    assert!(crate::mergequeue::setup::unjudged(&h.evidence));
    assert!(emergency_health(&h), "the project hears it");
    assert!(w.door.warnings("target_red").is_empty(), "never RED");
    let said = w.door.warnings("gate_killed");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("UNJUDGED, not red")
            && said[0].contains("peak 24.1 GiB of a 24.9 GiB cap")
            // The cap is the operator's; no config key is named to a model that cannot raise it.
            && said[0].contains("the operator's call — tell them")
            && !said[0].contains("providers.toml"),
        "{}",
        said[0]
    );
    assert!(
        w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .all(|r| r.kind != ReviewKind::Target),
        "no reviewer is sent to find what in the code broke it"
    );
    let notice = crate::mergequeue::notices::health(&h);
    assert!(
        notice.starts_with("The merge queue CANNOT JUDGE"),
        "{notice}"
    );
    assert_eq!(*w.door.repositories.lock().unwrap(), vec![w.key()]);
}

/// A gate that could not run - the verdict a host produces when its poll was not answered, or
/// when ssh could not dial it. Nothing about the code was read.
struct CouldNotRunGate {
    runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl CouldNotRunGate {
    fn new() -> (CouldNotRunGate, Arc<std::sync::atomic::AtomicUsize>) {
        let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        (CouldNotRunGate { runs: runs.clone() }, runs)
    }
}

impl GateRunner for CouldNotRunGate {
    fn run(&self, _wt: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        GateRun {
            steps: steps
                .iter()
                .map(|s| letibot_tokencore::store::MergeGateStep {
                    command: s.clone(),
                    outcome: letibot_tokencore::store::MergeGateOutcome::NotRun,
                    output: String::new(),
                    started_ms: 0,
                    elapsed_ms: 0,
                })
                .collect(),
            verdict: GateVerdict::Infra(
                "the gate could not run on the declared host: asking how `lab2x1` is doing on \
                 lab2x1 did not answer within 30 s and the ssh this daemon started was killed with \
                 its whole process group. Nothing was judged — the tip is UNJUDGED, not red, and \
                 the queue is not halted by it: it is gated again on a later pass."
                    .into(),
            ),
        }
    }
}

/// A gate that could not run does not halt the queue - the halt, pinned: a poll
/// slower than ten seconds on a busy machine sent the target `blocked`, which stops BOTH
/// queues, and four branches sat behind a healthy host.
#[test]
fn a_gate_that_could_not_run_leaves_the_target_gating_and_tries_again_by_itself() {
    let w = World::new("unjudgedretry");
    let (gate, runs) = CouldNotRunGate::new();
    let q = w.auto_worker(Arc::new(gate), "a");
    run(&q, 2);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Gating, "{h:?}");
    assert!(h.evidence.starts_with(UNJUDGED_RETRY), "{}", h.evidence);
    assert!(h.evidence.contains("UNJUDGED, not red"), "{}", h.evidence);
    // Nothing is in doubt about the code: no red tip, no review of the target, no emergency.
    assert!(!emergency_health(&h), "nothing to ring a project about");
    assert!(w.door.warnings("target_red").is_empty(), "never RED");
    assert!(
        w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .all(|r| r.kind != ReviewKind::Target),
        "nobody is sent to find what in the code broke it"
    );
    // Said once, on the hub, so an operator learns the host is not answering - and once per tip
    // not once per attempt.
    let said = w.door.warnings("target_unjudged");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("UNJUDGED"), "{}", said[0]);
    // The window: the very next pass does not dial the host again. Without it a broken
    // `gate_host` would be one ssh attempt per second, because the worker goes again at once when
    // a pass worked.
    assert_eq!(runs.load(std::sync::atomic::Ordering::Relaxed), 1);
    run(&q, 2);
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the host is not asked again inside its retry window"
    );
    // ... and once the window is out, the next pass gates the tip again - by itself, which is the
    // whole point: no `/queue regate`, no restart, no operator.
    let mut backdated = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    backdated.checked_ms -= UNJUDGED_RETRY_MS;
    w.store().set_target_health(&backdated, "test").unwrap();
    run(&q, 2);
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "the tip is gated again once the window is out"
    );
    // Still not blocked, and still not red - a host that keeps not answering is not a verdict.
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Gating, "{h:?}");
    assert!(w.door.warnings("target_red").is_empty());
}

/// A machine without the apparatus a step demands gives every run the same answer.
struct NoApparatusGate {
    runs: Arc<std::sync::atomic::AtomicUsize>,
}

impl GateRunner for NoApparatusGate {
    fn run(&self, _wt: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        crate::mergequeue::gate::not_run(
            steps,
            crate::mergequeue::gate::apparatus_absent_words(
                "LETIBOT_REQUIRE_APPARATUS=1 cargo test",
                "a usable confinement boundary",
                None,
            ),
        )
    }
}

/// The same tip on the same machine is not gated again for missing apparatus: each try was a whole
/// suite that could only end the same way. A regate or a new tip gates it.
#[test]
fn a_machine_without_the_apparatus_is_not_asked_again_at_the_same_tip() {
    let w = World::new("noapparatus");
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let q = w.auto_worker(Arc::new(NoApparatusGate { runs: runs.clone() }), "a");
    run(&q, 2);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Gating, "{h:?}");
    assert!(
        h.evidence.starts_with(&machine_unjudged()),
        "{}",
        h.evidence
    );
    assert!(h.evidence.contains("/queue regate main"), "{}", h.evidence);
    let said = w.door.warnings("target_unjudged");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("not gated again here"), "{}", said[0]);
    let mut backdated = h.clone();
    backdated.checked_ms -= UNJUDGED_RETRY_MS * 100;
    w.store().set_target_health(&backdated, "test").unwrap();
    run(&q, 2);
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "no retry window brings the same tip back"
    );
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    run(&q, 2);
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::Relaxed),
        2,
        "a regate gates it"
    );
}

/// A gate box without a tool a step runs: every run the same answer, until the box has it.
struct NoToolGate;

impl GateRunner for NoToolGate {
    fn run(&self, _wt: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
        crate::mergequeue::gate::not_run(
            steps,
            crate::mergequeue::gate::tool_absent_words(
                "lab1x3",
                &["cargo-nextest".to_string()],
                steps,
            ),
        )
    }
}

/// The target is `blocked` on that box and never red: the step's `no such command` was read as a
/// verdict once, put a reviewer into the code, halted both queues and sat for 28 hours.
#[test]
fn a_gate_box_without_a_tool_blocks_the_target_on_the_box_and_never_reds_it() {
    let w = World::new("gatelacks");
    let q = w.auto_worker(Arc::new(NoToolGate), "a");
    run(&q, 2);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Blocked, "{h:?}");
    assert!(
        h.evidence
            .starts_with("gate box `lab1x3` lacks `cargo-nextest`, so no step was started"),
        "{}",
        h.evidence
    );
    assert!(h.evidence.contains("UNJUDGED, not red"), "{}", h.evidence);
    assert!(
        !halts_reviews(&h),
        "a box is not the code: the review queue goes on"
    );
    assert!(w.door.warnings("target_red").is_empty(), "never RED");
    assert!(
        w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .all(|r| r.kind != ReviewKind::Target),
        "nobody is sent into the code for a box without a tool"
    );
    // Said once on the hubs, naming the tool and the way back.
    let said = w.door.warnings("target_unjudged");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("gate box `lab1x3` lacks `cargo-nextest`")
            && said[0].contains("/queue regate main"),
        "{}",
        said[0]
    );
}

/// A target nobody can name stops everything for it, so it is raised: the row said `blocked` on the
/// pane and nothing said it anywhere a person reads a warning, so the branches waiting for it sat
/// there.
#[test]
fn a_target_that_does_not_exist_is_said_once() {
    let w = World::new("missingtarget");
    let settings = QueueSettings {
        target: Some("release".into()),
        auto_gate: true,
        ..QueueSettings::default()
    };
    let q = w.worker_with(Arc::new(GreenGate), "a", settings);
    run(&q, 3);
    let h = w
        .store()
        .target_health(&w.key(), "release")
        .unwrap()
        .expect("the missing target's health is written");
    assert_eq!(h.state, HealthState::Blocked, "{h:?}");
    assert!(
        h.evidence.contains("does not exist in"),
        "{}: nothing lands on a branch that is not there",
        h.evidence
    );
    // Said once, and not once per pass.
    let said = w.door.warnings("target_unjudged");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("`release` is not a branch")
            && said[0].contains(&w.key())
            && said[0].contains("nothing lands on it"),
        "a reader is told which branch is missing, where, and what happens next: {}",
        said[0]
    );
}

/// A target can come back and go again. The warning is keyed on the tip and a target that is not
/// there has none, so the key was one fixed spelling for the life of the store: the second
/// disappearance was never said, and the branches waiting for it waited silently.
#[test]
fn a_target_that_comes_back_and_goes_again_is_said_again() {
    let w = World::new("missingtargetagain");
    let settings = QueueSettings {
        target: Some("release".into()),
        auto_gate: true,
        ..QueueSettings::default()
    };
    let q = w.worker_with(Arc::new(GreenGate), "a", settings.clone());
    run(&q, 3);
    assert_eq!(
        w.door.warnings("target_unjudged").len(),
        1,
        "said once when it went missing"
    );

    // The operator creates it, the queue sees it there, and then it goes again. It need not be
    // GREEN in between: a target that was gated and found red is still a target that was there.
    commit(
        &w.repo,
        "broken",
        "x\n",
        "a hand commit that breaks the gate",
    );
    sh(&w.repo, &["branch", "release", "main"]);
    let q = w.worker_with(Arc::new(LocalGate), "a", settings.clone());
    run(&q, 2);
    sh(&w.repo, &["branch", "-D", "release"]);
    run(&q, 3);
    let said = w.door.warnings("target_unjudged");
    assert_eq!(
        said.len(),
        2,
        "the second disappearance is news again: {said:?}"
    );
}

/// A branch whose own gate could not run goes back in line, and waits its window too - the
/// landing half of the same rule: parked `blocked` it needed `/queue restart`, and taken again on
/// the next pass it was one ssh attempt per second at a host that was down.
#[test]
fn a_landing_gate_that_could_not_run_goes_back_in_line_and_waits() {
    let w = World::new("unjudgedlanding");
    let (wt, base, head) = branch(&w.repo, "u", "u.txt");
    w.enqueue("u", &wt, &base, &head);
    let green = w.worker(Arc::new(GreenGate), "a");
    run(&green, 1);
    let m = w.accept("u", "test/a");
    let (gate, runs) = CouldNotRunGate::new();
    let q = {
        let env = env(Arc::new(gate), w.door.clone(), "a");
        RepoQueue::new(w.store(), w.repo.clone(), env)
    };
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert!(row.evidence.starts_with(UNJUDGED_RETRY), "{}", row.evidence);
    assert!(
        row.evidence.contains("goes back in line"),
        "{}",
        row.evidence
    );
    let attempts = runs.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(attempts, 1, "one attempt, then the window");
    run(&q, 2);
    assert_eq!(
        runs.load(std::sync::atomic::Ordering::Relaxed),
        attempts,
        "the branch is not taken again inside its window"
    );
    // And it is still the operator's to unstick or wait out: the row is not `blocked`.
    assert_ne!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Blocked
    );
}

/// A gate whose filesystem is under `[queue] gate_min_free` does not start, and its row says the
/// disk's own numbers. A gate run anyway would spend its budget failing in the linker and be read
/// as a fault in the branch.
struct NoDiskGate {
    ran: Arc<std::sync::atomic::AtomicBool>,
}

impl GateRunner for NoDiskGate {
    fn run(&self, _wt: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
        self.ran.store(true, std::sync::atomic::Ordering::Relaxed);
        GreenGate.run(_wt, steps, _ctl)
    }

    fn name(&self) -> String {
        "local".into()
    }

    /// A floor no filesystem meets: the refusal, without touching a real disk.
    fn gate_policy(&self) -> crate::mergequeue::gate_cache::Policy {
        crate::mergequeue::gate_cache::Policy {
            min_free: u64::MAX / 2,
            ..Default::default()
        }
    }
}

#[test]
fn a_gate_under_the_disk_floor_is_not_run_and_its_row_says_the_numbers() {
    let w = World::new("lowdisk");
    let (wt, base, head) = branch(&w.repo, "ld", "ld.txt");
    w.enqueue("ld", &wt, &base, &head);
    // Approved by a queue with room, so the row under test is the LANDING's gate.
    let green = w.worker(Arc::new(GreenGate), "a");
    run(&green, 1);
    let m = w.accept("ld", "test/a");
    let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
    // The same owner as the queue above: the lease is this fixture's, and a second owner would be
    // a second daemon that cannot take it.
    let q = w.worker(Arc::new(NoDiskGate { ran: ran.clone() }), "a");
    run(&q, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert!(
        !ran.load(std::sync::atomic::Ordering::Relaxed),
        "the gate ran although its filesystem is under the floor: {row:?}"
    );
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert!(row.evidence.starts_with(UNJUDGED_RETRY), "{}", row.evidence);
    for want in ["gate not run: ", "free on ", "needs ", "gate_min_free"] {
        assert!(row.evidence.contains(want), "{want}: {}", row.evidence);
    }
    // Said once, where the repository's sessions hear it - and it is not a red target: nothing
    // about the branch is in doubt, so nobody is sent to find what broke it.
    let said = w.door.warnings("queue_blocked");
    assert!(said.iter().any(|s| s.contains("gate not run")), "{said:?}");
    assert!(w.door.warnings("merge_failed").is_empty(), "never a red");
}

/// A daemon seated ABOVE a repository is none of its session daemons - the operator's `/home/dead`
/// daemon took letibot's lease, gated its `main`, and showed `‼ main RED` to a session about the box's
/// RSS. Seated in the directory that holds it, it takes no lease and says nothing; the row waits.
#[test]
fn a_daemon_above_a_repository_neither_takes_its_lease_nor_shows_its_red() {
    let w = World::new("ancestor");
    commit(&w.repo, "broken", "x\n", "red");
    let (wt, base, head) = branch(&w.repo, "anc", "anc.txt");
    w.enqueue("anc", &wt, &base, &head);
    let other = w.dir.0.join("other");
    std::fs::create_dir_all(&other).unwrap();
    sh(&other, &["init", "-q", "-b", "main"]);
    let home = w.dir.0.clone();

    assert_eq!(crate::mergequeue::repository_of_workspace(&home), None);
    assert!(!crate::mergequeue::serves(&home, &w.repo));
    assert!(
        !crate::mergequeue::serves(&w.repo, &w.repo),
        "nothing configured serves nothing"
    );
    let assigned = crate::mergequeue::settings::QueueSettings {
        serve: vec![PathBuf::from(".")],
        ..Default::default()
    };
    assert!(
        crate::mergequeue::assigned_repositories(&w.repo, &assigned).contains(&w.key()),
        "serve `.` assigns the repository the workspace is in"
    );
    assert!(
        crate::mergequeue::assigned_repositories(&wt, &assigned).contains(&w.key()),
        "a worktree is its repository's"
    );
    assert!(
        !crate::mergequeue::assigned_repositories(&other, &assigned).contains(&w.key()),
        "another repository is not assigned by `.`"
    );
    assert!(
        crate::mergequeue::assigned_repositories(&home, &assigned).is_empty(),
        "a parent folder is in no repository, so `.` assigns none"
    );

    let serve_for =
        |workspace: PathBuf, who: &str, settings: QueueSettings, until: &dyn Fn(&Store) -> bool| {
            let e = env_with(Arc::new(LocalGate), w.door.clone(), who, settings);
            let service = QueueService {
                store_path: w.db.clone(),
                workspace,
                env: e,
                not_target_said: Default::default(),
                holder_said: Default::default(),
            };
            let stop = Arc::new(AtomicBool::new(false));
            let h = std::thread::spawn({
                let stop = stop.clone();
                move || service.run(&stop)
            });
            let s = w.store();
            // A CEILING, not a claim about the box: the gate this waits for runs a real shell and the
            // whole library's tests run in parallel, so a red here at twenty seconds was the machine.
            crate::testing::wait_until(Duration::from_secs(120), || until(&s));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            h.join().unwrap();
        };

    // The ancestor: three supervisor passes' worth of time, and nothing.
    let started = std::time::Instant::now();
    serve_for(home, "home", QueueSettings::default(), &|_| {
        started.elapsed() > Duration::from_millis(4500)
    });
    assert!(
        w.store().queue_leases().unwrap().is_empty(),
        "no lease taken"
    );
    assert!(
        w.store().target_health(&w.key(), "main").unwrap().is_none(),
        "nothing gated"
    );
    assert!(
        w.door.events.lock().unwrap().is_empty(),
        "nothing said on its hubs"
    );
    assert_eq!(
        w.store().review_row("anc").unwrap().unwrap().state,
        ReviewState::Waiting,
        "the row waits for a daemon seated in its repository"
    );

    // The repository's own daemon, assigned it: the lease, the gate, and the red said for THIS
    // repository.
    serve_for(
        w.repo.clone(),
        "repo",
        QueueSettings {
            serve: vec![PathBuf::from(".")],
            ..Default::default()
        },
        &|s| {
            s.target_health(&w.key(), "main")
                .ok()
                .flatten()
                .is_some_and(|h| h.state == HealthState::Red)
        },
    );
    let h = w
        .store()
        .target_health(&w.key(), "main")
        .unwrap()
        .expect("the repository's daemon gated its tip");
    assert_eq!(h.state, HealthState::Red, "{h:?}");
    let scoped = w.door.scoped.lock().unwrap().clone();
    assert!(
        scoped.contains(&(w.key(), "target_red".to_string())),
        "the red is published for the repository, not on every hub: {scoped:?}"
    );
}

/// Nothing is discovered: a daemon in a parent folder or inside a repository with no
/// assignment serves no queue, takes no lease, gates nothing and says nothing.
#[test]
fn a_daemon_with_no_assignment_takes_no_lease() {
    let w = World::new("unassigned");
    let (wt, base, head) = branch(&w.repo, "un", "un.txt");
    w.enqueue("un", &wt, &base, &head);
    for (label, workspace) in [
        ("parent folder", w.dir.0.clone()),
        ("inside the repo", w.repo.clone()),
    ] {
        let e = env_with(
            Arc::new(GreenGate),
            w.door.clone(),
            label,
            QueueSettings::default(),
        );
        let service = QueueService {
            store_path: w.db.clone(),
            workspace: workspace.clone(),
            env: e,
            not_target_said: Default::default(),
            holder_said: Default::default(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let h = std::thread::spawn({
            let stop = stop.clone();
            move || service.run(&stop)
        });
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(4500) {
            std::thread::sleep(Duration::from_millis(100));
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        h.join().unwrap();
        assert!(
            w.store().queue_leases().unwrap().is_empty(),
            "{label}: no lease taken"
        );
        assert!(
            w.store().target_health(&w.key(), "main").unwrap().is_none(),
            "{label}: nothing gated"
        );
        assert_eq!(
            w.store().review_row("un").unwrap().unwrap().state,
            ReviewState::Waiting,
            "{label}: the row waits for an assigned daemon"
        );
        let line = crate::mergequeue::serving_line(&workspace);
        assert!(line.contains("serves no queue"), "{label}: {line}");
    }
    assert!(
        w.door.events.lock().unwrap().is_empty(),
        "nothing said on its hubs"
    );
}

/// `[queue] serve` assigns the repositories named, relative to the workspace, and only those.
#[test]
fn an_explicit_serve_list_assigns_only_the_repository_named() {
    let dir = TempDir::new("serve-list");
    let one = repo_with_agents(&dir.0, "one", Some(GATE_MD));
    let two = repo_with_agents(&dir.0, "two", Some(GATE_MD));
    std::fs::write(dir.0.join("leticode.toml"), "[queue]\nserve = [\"one\"]\n").unwrap();
    let one_key = one.display().to_string();
    let two_key = two.display().to_string();
    let db = dir.0.join("sessions.db");
    let door = Arc::new(Door::default());
    let (store, leases) = leases_seen_over(
        &dir.0,
        &db,
        door,
        "a",
        "a health row for the assigned repository",
        &|s| s.target_health(&one_key, "main").unwrap().is_some(),
    );
    assert_eq!(
        leases,
        vec![one_key.clone()],
        "the assigned repository is served and the other is not"
    );
    assert!(
        store.target_health(&two_key, "main").unwrap().is_none(),
        "no health row for the repository not assigned"
    );
    let line = crate::mergequeue::serving_line(&dir.0);
    assert!(
        line.contains(&one_key) && !line.contains(&two_key),
        "{line}"
    );
}

/// Another daemon's live lease is refused, not stolen, and the refusal names the owner.
#[test]
fn a_second_daemon_refuses_a_repository_another_holds_and_names_it() {
    let w = World::new("both-claim");
    let first = me("first");
    let now = gate::now_ms();
    assert!(matches!(
        w.store()
            .acquire_queue_lease(&w.key(), &first, now, LEASE_TTL_MS)
            .unwrap(),
        LeaseOutcome::Held { .. }
    ));
    let held = match w
        .store()
        .acquire_queue_lease(&w.key(), &me("second"), now, LEASE_TTL_MS)
        .unwrap()
    {
        LeaseOutcome::HeldBy(l) => l,
        other => panic!("second claim should be refused: {other:?}"),
    };
    let line = already_held_line(&w.key(), &held);
    assert!(
        line.contains("first") && line.contains(&w.key()) && line.contains("one owner"),
        "the refusal names the first owner: {line}"
    );

    let e = env_with(
        Arc::new(GreenGate),
        w.door.clone(),
        "second",
        QueueSettings {
            serve: vec![PathBuf::from(".")],
            ..Default::default()
        },
    );
    let service = QueueService {
        store_path: w.db.clone(),
        workspace: w.repo.clone(),
        env: e,
        not_target_said: Default::default(),
        holder_said: Default::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let h = std::thread::spawn({
        let stop = stop.clone();
        move || service.run(&stop)
    });
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(3000) {
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    h.join().unwrap();
    let lease = w
        .store()
        .queue_leases()
        .unwrap()
        .into_iter()
        .find(|l| l.repository == w.key())
        .expect("the first holder's lease");
    assert_eq!(
        lease.owner, first.owner,
        "the second daemon did not take over"
    );
    assert!(
        w.store().target_health(&w.key(), "main").unwrap().is_none(),
        "the second daemon ran no gate"
    );
}

/// `--no-queue`: a daemon seated in a package's worktree serves no queue - it claims no
/// lease and gates nothing, and the flag is the whole of the difference. The defect
///
#[test]
fn a_daemon_started_with_no_queue_on_a_worktree_never_takes_the_lease() {
    use letibot_sessionlog::registry::Registry;
    let w = World::new("noqueue");
    let (wt, _, _) = branch(&w.repo, "nq", "nq.txt");
    let mut cfg = crate::config::Config::for_this_box(&wt);
    cfg.store = Some(w.db.clone());

    cfg.serve_queues = false;
    let stop = Arc::new(AtomicBool::new(false));
    let spawned = crate::mergequeue::spawn_for(
        &cfg,
        stop.clone(),
        Registry::new(),
        Arc::new(letibot_tools::builtins::verdict::ReviewDesk::new()),
        Arc::new(crate::mergequeue::review::claude::Runs::new()),
    );
    assert!(
        spawned.is_none(),
        "a --no-queue daemon starts no queue thread at all"
    );
    // Four supervisor passes' worth of time - how the neighbour test measures *it did nothing*
    // a supervisor that meant to claim would have by now. A negative check: the absence is the
    // subject, so it waits out the window and says nothing happened.
    let started = std::time::Instant::now();
    while started.elapsed() < Duration::from_millis(4500) {
        std::thread::sleep(Duration::from_millis(100));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        w.store().queue_leases().unwrap().is_empty(),
        "no lease taken"
    );
    assert!(
        w.store().target_health(&w.key(), "main").unwrap().is_none(),
        "nothing gated"
    );

    // The same worktree and the same store without the flag, assigned its repository: the
    // lease IS taken - so the two assertions above are about the flag, not a daemon that could
    // never claim here.
    std::fs::write(
        w.dir.0.join("leticode.toml"),
        format!("[queue]\nserve = [\"{}\"]\n", w.repo.display()),
    )
    .unwrap();
    cfg.serve_queues = true;
    let stop = Arc::new(AtomicBool::new(false));
    let spawned = crate::mergequeue::spawn_for(
        &cfg,
        stop.clone(),
        Registry::new(),
        Arc::new(letibot_tools::builtins::verdict::ReviewDesk::new()),
        Arc::new(crate::mergequeue::review::claude::Runs::new()),
    )
    .expect("the queue's thread starts without --no-queue");
    assert!(
        crate::testing::wait_until(crate::testing::PATIENCE, || !w
            .store()
            .queue_leases()
            .unwrap()
            .is_empty()),
        "a daemon seated in a worktree never claimed its repository's lease"
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    spawned.join().unwrap();
}

/// The hubs a repository's alert reaches: the sessions whose workspace is that repository
/// or one of its worktrees, and the review queue's board - not a session seated above it.
#[test]
fn a_repositorys_alert_reaches_its_sessions_and_the_board_and_not_the_home_session() {
    use letibot_sessionlog::registry::{Registry, SessionWiring};
    let w = World::new("hubs");
    let (wt, _, _) = branch(&w.repo, "h", "h.txt");
    let s = w.store();
    let seat = |id: &str, ws: &Path| {
        s.put_session(&letibot_tokencore::store::SessionRecord {
            id: id.into(),
            title: None,
            model_id: String::new(),
            dialect_sha: String::new(),
            workspace_root: ws.display().to_string(),
            owner: String::new(),
            approvers: Vec::new(),
            role: None,
            parent_session_id: None,
        })
        .unwrap();
    };
    seat("s-home", &w.dir.0);
    seat("s-repo", &w.repo);
    seat("s-wt", &wt);
    let reg = Registry::new();
    // The review queue's session of THIS daemon - one per workspace, found by its shape
    // rather than by a constant every daemon on the box once shared.
    let board = crate::sessions::gatekeeper::session(&w.dir.0);
    let hubs: Vec<_> = ["s-home", "s-repo", "s-wt", board.as_str()]
        .iter()
        .map(|id| reg.create(*id, *id, SessionWiring::default()).unwrap())
        .collect();
    let reached = crate::mergequeue::publish_for_repository(
        &reg,
        Some(&w.db),
        &w.key(),
        SessionEvent::warning("target_red", "EMERGENCY"),
    );
    assert_eq!(reached, 3);
    let heard = |i: usize| {
        hubs[i]
            .retained()
            .iter()
            .any(|e| matches!(&e.event, SessionEvent::Warning { code, .. } if code == "target_red"))
    };
    assert!(
        !heard(0),
        "the home session hears nothing of letibot's main"
    );
    assert!(heard(1) && heard(2) && heard(3));
}

// ===== The queue is the repositories that asked for it =====

/// A repository named `name` under `under`, with `agents` as its `AGENTS.md` - and an
/// origin on `github.com/stroppy-io/…`, so a folder holding two of them is ONE project
/// ([`crate::mergequeue::git::repos_of_workspace`] keeps the children only when every
fn repo_with_agents(under: &Path, name: &str, agents: Option<&str>) -> PathBuf {
    let repo = under.join(name);
    std::fs::create_dir_all(&repo).unwrap();
    sh(&repo, &["init", "-q", "-b", "main"]);
    letibot_tools::testing::repo_config(&repo);
    sh(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            &format!("git@github.com:stroppy-io/{name}.git"),
        ],
    );
    if let Some(text) = agents {
        std::fs::write(repo.join("AGENTS.md"), text).unwrap();
    }
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    sh(&repo, &["add", "."]);
    sh(&repo, &["commit", "-q", "-m", "base"]);
    std::fs::canonicalize(repo).unwrap()
}

/// How long a supervisor fixture waits for the pass that writes the fact it is about - a
/// hang detector, not a budget: these tests need under a second on an idle box and minutes
/// on the merge gate's. It is ONE clock
pub(crate) const SERVE_BUDGET: Duration = Duration::from_secs(120);

/// Run a supervisor until `until` says so of the store, and SAY SO when it never does. `what` is the
/// fact, asserted after the service has stopped: a fixture that runs out of time must fail as *the pass
/// never wrote X*, never as a claim about the product it did not measure.
fn serve_until(
    workspace: &Path,
    gate: Arc<dyn GateRunner>,
    door: Arc<Door>,
    db: &Path,
    who: &str,
    what: &str,
    until: &dyn Fn(&Store) -> bool,
) -> Store {
    let settings = crate::mergequeue::settings::for_repository(workspace).unwrap_or_default();
    let service = QueueService {
        store_path: db.to_path_buf(),
        workspace: workspace.to_path_buf(),
        // These fixtures are about a served repository's auto-gated target, so the opt-in is on.
        env: env_with(
            gate,
            door,
            who,
            QueueSettings {
                auto_gate: true,
                ..settings
            },
        ),
        not_target_said: Default::default(),
        holder_said: Default::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let h = std::thread::spawn({
        let stop = stop.clone();
        move || service.run(&stop)
    });
    let s = Store::open(db).unwrap();
    let reached = crate::testing::wait_until(SERVE_BUDGET, || until(&s));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    h.join().unwrap();
    assert!(
        reached,
        "no pass of the supervisor did `{what}` within {} s — the box this ran on could not \
         manage one pass in that time, so nothing here is a measurement of the queue",
        SERVE_BUDGET.as_secs()
    );
    s
}

/// Serve `workspace` for a few passes, and record every lease held at any observation - a
/// lease is given up when the service stops, so *was it ever claimed* is answered by what
/// was seen while it ran. The stop condition is the caller's fact and nothing else
fn leases_seen_over(
    workspace: &Path,
    db: &Path,
    door: Arc<Door>,
    who: &str,
    what: &str,
    done: &dyn Fn(&Store) -> bool,
) -> (Store, Vec<String>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let watch = {
        let seen = seen.clone();
        move |s: &Store| {
            for l in s.queue_leases().unwrap() {
                let mut said = seen.lock().unwrap();
                if !said.contains(&l.repository) {
                    said.push(l.repository.clone());
                }
            }
            done(s)
        }
    };
    let store = serve_until(workspace, Arc::new(GreenGate), door, db, who, what, &watch);
    let out = seen.lock().unwrap().clone();
    (store, out)
}

/// A repository whose target declares no `Merge gate` is not a queue target, or it would be red
/// everywhere with nobody acting on it.
#[test]
fn a_repository_with_no_merge_gate_is_not_a_queue_target() {
    let dir = TempDir::new("opt-in");
    let queued = repo_with_agents(&dir.0, "one", Some(GATE_MD));
    let never = repo_with_agents(
        &dir.0,
        "two",
        Some("# agents\n\nNothing about a gate here.\n"),
    );
    // The operator's old parent-folder discovery is now an explicit opt-in.
    std::fs::write(
        dir.0.join("leticode.toml"),
        "[queue]\nserve_subrepos = true\n",
    )
    .unwrap();
    let settings = crate::mergequeue::settings::for_repository(&dir.0).unwrap();
    assert_eq!(
        crate::mergequeue::assigned_repositories(&dir.0, &settings).len(),
        2,
        "one project of two repositories, opted in: both are found, and only one asked"
    );
    let queued_key = queued.display().to_string();
    let never_key = never.display().to_string();
    let db = dir.0.join("sessions.db");
    let door = Arc::new(Door::default());
    // The fact this test then asserts, and not the lease - the health row is written by the
    // worker's first pass, after the lease, so measuring the lease alone left the assertion racing
    // the pass. See [`leases_seen_over`].
    let (store, leases) = leases_seen_over(
        &dir.0,
        &db,
        door.clone(),
        "a",
        "a health row for the repository that asked",
        &|s| s.target_health(&queued_key, "main").unwrap().is_some(),
    );
    assert_eq!(
        leases,
        vec![queued_key.clone()],
        "only the repository that asked is served"
    );
    assert!(
        store.target_health(&never_key, "main").unwrap().is_none(),
        "and no health row was written for the other: nothing is `blocked` about it"
    );
    assert!(
        store.target_health(&queued_key, "main").unwrap().is_some(),
        "the one that asked was gated"
    );
    assert!(
        !door.events.lock().unwrap().iter().any(|e| {
            matches!(e, SessionEvent::Warning { detail, .. } if detail.contains(&never_key))
        }),
        "nothing about it is said on any hub"
    );
    assert!(
        store
            .recent_transitions(crate::mergequeue::RECENT_MOVES)
            .unwrap()
            .iter()
            .all(|t| t.repository != never_key),
        "and nothing moves for it"
    );

    // The section is the whole of the opt-in, so committing one is the whole of what it takes
    // to be served: the next pass asks again and claims the lease.
    commit(&never, "AGENTS.md", GATE_MD, "declare a merge gate");
    let (store, leases) = leases_seen_over(
        &dir.0,
        &db,
        door.clone(),
        "a",
        "a health row for the repository that just declared a gate",
        &|s| s.target_health(&never_key, "main").unwrap().is_some(),
    );
    let mut leases = leases;
    leases.sort();
    assert_eq!(
        leases,
        vec![queued_key, never_key.clone()],
        "a repository that gains the section is served on the next pass"
    );
    assert!(
        store.target_health(&never_key, "main").unwrap().is_some(),
        "and gated, as any queue target is"
    );
}

/// A stale lease whose holder is gone is given up by whoever passes - the operator's store held
/// `queue_lease` rows from daemons dead for weeks, each drawn as *served by* a pid nobody could reach.
/// Takeover needs a claimant and nobody serves those repositories; a supervisor's pass sweeps them.
#[test]
fn a_stale_lease_whose_holder_is_gone_is_released_by_a_passing_supervisor() {
    let dir = TempDir::new("stale-lease");
    let db = dir.0.join("sessions.db");
    let store = Store::open(&db).unwrap();
    let now = gate::now_ms();
    // No such pid: above every box's `pid_max` and inside `pid_t`, so the kernel answers
    // *gone* on either platform rather than the test having to kill something to make it so.
    let dead_pid = 999_999_999u32;
    let claim = |owner: &str, pid: u32| LeaseClaim {
        owner: owner.into(),
        pid,
        host: "test".into(),
        build: "harnessd test".into(),
    };
    let long_ago = now - 10 * 60_000;
    for (repo, owner, pid, at) in [
        ("/projects/letim", "letim/1/1", dead_pid, long_ago),
        ("/projects/fctop", "fctop/2/2", std::process::id(), long_ago),
        ("/projects/stroppy", "stroppy/3/3", dead_pid, now),
    ] {
        assert!(matches!(
            store
                .acquire_queue_lease(repo, &claim(owner, pid), at, LEASE_TTL_MS)
                .unwrap(),
            LeaseOutcome::Held { .. }
        ));
    }
    // A workspace that is a session of no repository at all: the sweep is the SUPERVISOR's, which
    // is the half that matters - the rows the operator saw were for repositories nobody passes on.
    let door = Arc::new(Door::default());
    let store = serve_until(
        &dir.0,
        Arc::new(GreenGate),
        door.clone(),
        &db,
        "me",
        "the sweep of a lease whose holder is gone",
        &|s| s.queue_leases().unwrap().len() == 2,
    );
    let left: Vec<String> = store
        .queue_leases()
        .unwrap()
        .into_iter()
        .map(|l| l.repository)
        .collect();
    assert_eq!(
        left,
        vec![
            "/projects/fctop".to_string(),
            "/projects/stroppy".to_string()
        ],
        "the dead daemon's lease is gone; a live pid's and a fresh heartbeat's are not"
    );
    let moves = store.transitions("lease", "/projects/letim").unwrap();
    let last = moves.last().expect("the release is in the history");
    assert_eq!(last.to_state, "released");
    assert_eq!(last.from_state.as_deref(), Some("letim/1/1"));
    // The age is not exactly 600. `long_ago` is ten minutes before `now` and the sweeping pass
    // computes the age when IT runs - a second or two later. The pid is the claim; the age is a range.
    let said = &last.why;
    let age: u64 = said
        .split(" s old")
        .next()
        .and_then(|head| head.rsplit(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    assert!(
        said.contains("999999999") && (600..3600).contains(&age),
        "the history says which pid and how old the heartbeat was: {said}"
    );
    assert_eq!(
        store.transitions("lease", "/projects/fctop").unwrap().len(),
        1,
        "a pid that IS running here keeps its row — the sweep deletes no live daemon's lease"
    );
    assert!(
        door.events.lock().unwrap().is_empty(),
        "it is said in the store's history, not on a hub: a dead lease is not an alarm"
    );
}

// ===== A gate does not stop the review queue =====

/// A gate held shut until the test opens it - a thirty-minute gate in miniature. It counts
/// its runs and, like every real runner, ends `stopped` when the daemon stops.
#[derive(Default)]
struct Held {
    open: AtomicBool,
    runs: Mutex<usize>,
}

impl Held {
    fn open(&self) {
        self.open.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn runs(&self) -> usize {
        *self.runs.lock().unwrap()
    }
}

impl GateRunner for Held {
    fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        *self.runs.lock().unwrap() += 1;
        while !self.open.load(std::sync::atomic::Ordering::Relaxed) {
            if ctl.stop.load(std::sync::atomic::Ordering::Relaxed) {
                return GateRun {
                    steps: vec![],
                    verdict: gate::GateVerdict::Stopped("the daemon is stopping".into()),
                };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        GreenGate.run(wt, steps, ctl)
    }
}

/// Run passes until `done` holds - `what` is the fact, and the ceiling is a hang detector, not a
/// budget: a box slow enough to need more must fail as *a pass never did X*, not as `never happened`.
fn pass_until(q: &RepoQueue, what: &str, done: impl Fn() -> bool) {
    let stop = AtomicBool::new(false);
    let found = crate::testing::wait_until(SERVE_BUDGET, || {
        if done() {
            return true;
        }
        assert_ne!(q.pass(&stop).unwrap(), Pass::LostLease);
        false
    });
    assert!(
        found,
        "no pass did `{what}` within {} s",
        SERVE_BUDGET.as_secs()
    );
}

/// The freeze: while the target's gate runs - here, for as long as the test keeps it
/// shut - a pass still returns at once, claims a review, and enforces a reviewer's deadline; and
/// what the landings wait for is said: `gate running on <sha> for Nm`.
#[test]
fn a_running_gate_does_not_stop_claims_or_deadlines() {
    let w = World::new("gate-freeze");
    let held = Arc::new(Held::default());
    let q = w.auto_worker(held.clone(), "a");
    let stop = AtomicBool::new(false);

    let started = std::time::Instant::now();
    q.pass(&stop).unwrap();
    assert!(q.gate_in_flight(), "the target's tip is being gated");
    let tip = w.tip();
    let said = q.gate_running().expect("the reason the landings wait");
    assert!(
        said.starts_with(&format!("gate running on {}", &tip[..10])) && said.ends_with("for 0m"),
        "{said}"
    );
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Gating);

    // A review enqueued mid-gate is claimed mid-gate.
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    q.pass(&stop).unwrap();
    let r = w.store().review_row("one").unwrap().unwrap();
    assert_eq!(
        r.state,
        ReviewState::Reviewing,
        "claimed while the gate runs: {r:?}"
    );
    assert!(*w.door.rung.lock().unwrap() >= 1, "and the reviewers rung");

    // Its reviewer started and ran past its deadline: enforced mid-gate.
    assert!(
        w.store()
            .move_review(
                "one",
                ReviewState::Reviewing,
                ReviewState::Reviewing,
                &Move::new("test", "the reviewer started")
                    .set("reviewer", "sub-1")
                    .set("deadline_ms", 1u64),
                gate::now_ms(),
            )
            .unwrap()
    );
    q.pass(&stop).unwrap();
    let late: Vec<_> = w
        .store()
        .transitions("review", "one")
        .unwrap()
        .into_iter()
        .filter(|t| t.to_state == "waiting" && t.why.contains("deadline"))
        .collect();
    assert_eq!(late.len(), 1, "the late reviewer was stopped mid-gate");
    assert_eq!(w.store().review_row("one").unwrap().unwrap().attempts, 1);
    assert!(
        started.elapsed() < SERVE_BUDGET,
        "four passes took {:?} while the gate was held shut — a pass that WAITED for the gate \
         would never return at all, so this is a hang detector and not a budget on the box",
        started.elapsed()
    );
    assert!(q.gate_in_flight(), "and the gate is still running");
    assert_eq!(
        w.store()
            .target_health(&w.key(), "main")
            .unwrap()
            .unwrap()
            .state,
        HealthState::Gating
    );

    held.open();
    pass_until(&q, "the gate's verdict applied", || !q.gate_in_flight());
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Green, "{h:?}");
    assert_eq!(held.runs(), 1, "one gate of the tip, not one per pass");
    assert!(q.gate_running().is_none());
}

/// A gate's verdict is applied exactly once - however many passes look at it while it runs
/// and after it ended - and a landing's gate is never started twice.
#[test]
fn a_gate_verdict_is_applied_exactly_once() {
    let w = World::new("gate-once");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q0 = w.worker(Arc::new(GreenGate), "a");
    run(&q0, 1);
    let m = w.accept("one", "test/a");
    drop(q0);

    let held = Arc::new(Held::default());
    let q = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(held.clone(), w.door.clone(), "a"),
    );
    let stop = AtomicBool::new(false);
    // The gate runs on its own thread: under load the passes below can all return before it
    // starts, and the count then reads 0 (seen twice in full workspace runs). Wait for it to be
    // running, then pass again - the claim is that more passes do not start a second one.
    pass_until(&q, "a gate to start", || held.runs() >= 1);
    for _ in 0..5 {
        q.pass(&stop).unwrap();
    }
    assert_eq!(held.runs(), 1, "one landing gate");
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Gating);
    let said = q.gate_running().unwrap();
    assert!(
        said.starts_with(&format!(
            "gate running on {}",
            &row.rebased_sha.as_deref().unwrap()[..10]
        )),
        "{said}"
    );

    held.open();
    pass_until(&q, "the merge row landed", || {
        w.store().merge_row(&m).unwrap().unwrap().state == MergeState::Landed
    });
    for _ in 0..3 {
        q.pass(&stop).unwrap();
    }
    let history: Vec<String> = w
        .store()
        .transitions("merge", &m)
        .unwrap()
        .into_iter()
        .map(|t| t.to_state)
        .collect();
    assert_eq!(history, vec!["queued", "gating", "gating", "landed"]);
    assert_eq!(held.runs(), 1);
    let greens = w
        .store()
        .transitions("target", "main")
        .unwrap()
        .into_iter()
        .filter(|t| t.to_state == "green")
        .count();
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.sha, w.tip(), "green at the landed tree: {h:?}");
    assert!(greens >= 1);
}

/// A worker that ends mid-gate leaves nothing `gating`: the gate is killed, its row goes back
/// in line, and the next worker gates it again and lands it once.
#[test]
fn a_worker_stopped_mid_gate_puts_the_row_back_and_the_next_one_lands_it() {
    let w = World::new("gate-restart");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q0 = w.worker(Arc::new(GreenGate), "a");
    run(&q0, 1);
    let m = w.accept("one", "test/a");
    drop(q0);

    let held = Arc::new(Held::default());
    let q1 = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(held.clone(), w.door.clone(), "a"),
    );
    q1.pass(&AtomicBool::new(false)).unwrap();
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Gating
    );
    let started = std::time::Instant::now();
    drop(q1);
    assert!(started.elapsed() < Duration::from_secs(5));
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Queued, "{row:?}");
    assert_eq!(row.owner, "");
    assert_eq!(w.tip(), base, "nothing landed");

    held.open();
    let q2 = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(held.clone(), w.door.clone(), "a"),
    );
    run(&q2, 2);
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert_eq!(held.runs(), 2, "gated again, once");
}

/// A worker that died mid-gate without winding down (a panic, an abort) leaves a `gating`
/// row and a `gating` tip under its own name. The next worker adopts neither as running: the row
/// goes back in line and the tip is gated again.
#[test]
fn a_gate_nobody_runs_any_more_is_run_again() {
    let w = World::new("gate-orphan");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q0 = w.worker(Arc::new(GreenGate), "a");
    run(&q0, 1);
    let m = w.accept("one", "test/a");
    drop(q0);

    let held = Arc::new(Held::default());
    let q1 = RepoQueue::new(
        w.store(),
        w.repo.clone(),
        env(held.clone(), w.door.clone(), "a"),
    );
    q1.pass(&AtomicBool::new(false)).unwrap();
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Gating
    );
    // Gone without a word: its gate thread ends, and nobody applies the verdict.
    std::mem::forget(q1);
    held.open();

    let q2 = w.worker(Arc::new(GreenGate), "a");
    run(&q2, 2);
    let history = w.store().transitions("merge", &m).unwrap();
    assert!(
        history
            .iter()
            .any(|t| t.to_state == "queued" && t.why.contains("restarted mid-gate")),
        "{history:?}"
    );
    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert_eq!(history.iter().filter(|t| t.to_state == "landed").count(), 1);
}

/// A landed branch whose child session is still live keeps its tree, and that is said - on the repository's hubs, not only in the daemon's log.
#[test]
fn a_landed_branch_whose_session_is_live_keeps_its_tree_and_says_so() {
    let w = World::new("livechild");
    let (wt, base, head) = branch(&w.repo, "live", "live.txt");
    w.enqueue("live", &wt, &base, &head);
    w.door.live.lock().unwrap().push("s-live".into());
    let q = w.worker(Arc::new(GreenGate), "a");
    run(&q, 1);
    let m = w.accept("live", "test/a");
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Landed
    );
    assert!(
        wt.exists(),
        "a live child's tree is not removed from under it"
    );
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("s-live") && said[0].contains("still live"),
        "{}",
        said[0]
    );
}

// ===== The resources a terminal row gives back =====

/// The sweep's own notes on one row's record, in order.
fn release_notes(w: &World, queue: &str, id: &str) -> Vec<String> {
    w.store()
        .transitions(queue, id)
        .unwrap()
        .into_iter()
        .map(|t| t.why)
        .filter(|why| why.starts_with("resources released") || why.starts_with("resources kept"))
        .collect()
}

/// A person's withdrawal of a row, as the verbs write it - the row is terminal before any pass.
fn withdraw(w: &World, id: &str) {
    let r = w.store().review_row(id).unwrap().unwrap();
    assert!(
        w.store()
            .move_review(
                id,
                r.state,
                ReviewState::Withdrawn,
                &Move::new("operator:s-op", "withdrawn: the operator landed it by hand"),
                gate::now_ms(),
            )
            .unwrap()
    );
}

/// A withdrawn row gives back its tree and its branch, and keeps its record. The operator's own
/// case: the branch was merged with `git merge --ff-only` (the queue was slow), so `landed`'s
/// retirement never ran - it is reached only by a landing the QUEUE made.
#[test]
fn a_withdrawn_row_gives_back_its_tree_and_branch_and_keeps_its_record() {
    let w = World::new("release-withdrawn");
    let (wt, base, head) = branch(&w.repo, "gone", "gone.txt");
    // A build cache inside the tree - excluded from git, so it is not the tree's work, and it goes
    // with the tree.
    std::fs::write(w.repo.join(".git/info/exclude"), "target/\n").unwrap();
    std::fs::create_dir_all(wt.join("target/debug")).unwrap();
    std::fs::write(wt.join("target/debug/blob"), vec![b'x'; 4096]).unwrap();
    // Landed by hand: everything the branch carries is on `main`, and nothing retired anything.
    sh(&w.repo, &["merge", "--ff-only", "agent/gone"]);
    w.enqueue("gone", &wt, &base, &head);
    withdraw(&w, "gone");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);

    let r = w.store().review_row("gone").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Withdrawn, "the record stays: {r:?}");
    assert_eq!(r.branch, "agent/gone");
    assert_eq!(r.base_sha, base, "and its shas");
    assert_eq!(r.head_sha, head);
    assert!(
        r.worktree.is_some(),
        "the row still says where the tree was"
    );
    assert!(
        !wt.exists(),
        "the tree is gone, and the build cache inside it: {}",
        wt.display()
    );
    assert_eq!(
        git::branch_head(&w.repo, "agent/gone"),
        None,
        "and so is the branch"
    );
    let notes = release_notes(&w, "review", "gone");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("resources released"), "{}", notes[0]);
    assert!(notes[0].contains(&wt.display().to_string()), "{}", notes[0]);
    assert!(notes[0].contains("agent/gone"), "{}", notes[0]);
    assert!(
        notes[0].contains(&head) && notes[0].contains(&base),
        "the note says which shas the record keeps: {}",
        notes[0]
    );
}

/// A landing done by hand is a landing - the row the queue itself withdraws as *already on
/// `main`* gives its tree back in the same pass, which is the case `landed` could not reach.
#[test]
fn a_branch_landed_by_hand_is_released_like_a_landing() {
    let w = World::new("release-byhand");
    let (wt, base, head) = branch(&w.repo, "byh", "byh.txt");
    w.enqueue("byh", &wt, &base, &head);
    sh(&w.repo, &["merge", "--ff-only", "agent/byh"]);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);

    let r = w.store().review_row("byh").unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Withdrawn, "{r:?}");
    assert!(r.evidence.contains("already on `main`"), "{}", r.evidence);
    assert!(!wt.exists(), "the tree goes with the withdrawal");
    assert_eq!(git::branch_head(&w.repo, "agent/byh"), None);
    assert_eq!(release_notes(&w, "review", "byh").len(), 1);
}

/// A tree a live session works in is left alone - and released once that session ends, which
/// a person need not do by hand.
#[test]
fn a_terminal_rows_tree_a_live_session_holds_is_left_alone() {
    let w = World::new("release-live");
    let (wt, base, head) = branch(&w.repo, "live2", "l2.txt");
    sh(&w.repo, &["merge", "--ff-only", "agent/live2"]);
    w.enqueue("live2", &wt, &base, &head);
    withdraw(&w, "live2");
    w.door.live.lock().unwrap().push("s-live2".into());
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 2);

    assert!(
        wt.exists(),
        "a live session's tree is not removed from under it"
    );
    assert_eq!(
        git::branch_head(&w.repo, "agent/live2"),
        Some(head),
        "and neither is the branch it has out"
    );
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "said once, not once per pass: {said:?}");
    assert!(
        said[0].contains("s-live2") && said[0].contains("still live"),
        "{}",
        said[0]
    );
    assert_eq!(
        release_notes(&w, "review", "live2").len(),
        1,
        "the record says it was kept"
    );

    // The session ends: the next pass releases what it held.
    w.door.live.lock().unwrap().clear();
    run(&q, 1);
    assert!(!wt.exists(), "released once nobody is in it");
    assert_eq!(git::branch_head(&w.repo, "agent/live2"), None);
}

/// The queue's own registry sees only this daemon's sessions: a tree whose session another
/// daemon holds, or that any process on the box has as its cwd, is kept too. A dead one goes.
#[test]
fn a_terminal_rows_tree_another_daemon_or_a_process_holds_is_left_alone() {
    let w = World::new("release-foreign");
    let (wt, base, head) = branch(&w.repo, "far", "far.txt");
    sh(&w.repo, &["merge", "--ff-only", "agent/far"]);
    w.enqueue("far", &wt, &base, &head);
    withdraw(&w, "far");
    // Another daemon on the box: a live process holding the writer row of a session in the tree.
    let other = a_process_in(&w, &w.repo, "sleep");
    let s = w.store();
    s.put_session(&letibot_tokencore::store::SessionRecord {
        id: "s-far".into(),
        title: None,
        model_id: "m".into(),
        dialect_sha: "sha".into(),
        workspace_root: wt.display().to_string(),
        owner: "dead".into(),
        role: None,
        approvers: vec![],
        parent_session_id: None,
    })
    .unwrap();
    s.claim_session_writer(
        "s-far",
        "other/1/1",
        other,
        &letibot_tools::lifecycle::box_id(),
        1,
        0,
    )
    .unwrap();
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 2);
    let kept = wt.exists();
    assert!(kept, "another daemon's live session keeps the tree");
    let said = w.door.warnings("queue_branch_kept");
    assert!(
        said.iter()
            .any(|w| w.contains("s-far") && w.contains(&format!("pid {other}"))),
        "the kept line names the session and its daemon: {said:?}"
    );

    // Its daemon is gone, and a process has its cwd inside the tree.
    a_process_gone(&w, other);
    let inside = a_process_in(&w, &wt, "sleep");
    run(&q, 1);
    let kept = wt.exists();
    assert!(kept, "a process cwd'd inside keeps the tree");

    // Nothing uses it any more: it goes.
    a_process_gone(&w, inside);
    run(&q, 1);
    assert!(!wt.exists(), "a tree nobody is in is released");
    assert_eq!(git::branch_head(&w.repo, "agent/far"), None);
}

/// A tree with work in it is kept, with the reason on the row and a raised line - the branch
/// may not carry what was never committed, so both stay.
#[test]
fn a_dirty_tree_is_kept_and_says_why() {
    let w = World::new("release-dirty");
    let (wt, base, head) = branch(&w.repo, "dirty", "d.txt");
    sh(&w.repo, &["merge", "--ff-only", "agent/dirty"]);
    w.enqueue("dirty", &wt, &base, &head);
    withdraw(&w, "dirty");
    std::fs::write(wt.join("draft.md"), "not committed anywhere\n").unwrap();
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 2);

    assert!(wt.exists(), "the tree is kept");
    assert_eq!(
        git::branch_head(&w.repo, "agent/dirty"),
        Some(head),
        "and the branch with it"
    );
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains("uncommitted") && said[0].contains("draft.md"),
        "{}",
        said[0]
    );
    let notes = release_notes(&w, "review", "dirty");
    assert_eq!(notes.len(), 1, "and the row says it: {notes:?}");
    assert!(notes[0].starts_with("resources kept"), "{}", notes[0]);
    assert!(notes[0].contains("draft.md"), "{}", notes[0]);
}

/// A terminal landing whose branch carries work the target does not have keeps both, and says why - the branch is the only copy of that work, so the tree it was worked in goes with it. This is the
/// half of the sweep a merge row answers to.
#[test]
fn a_failed_landings_branch_and_tree_are_kept_and_said() {
    let w = World::new("release-failed");
    // `broken` is the file the fixture's gate refuses, so the landing's own gate fails.
    let (wt, base, head) = branch(&w.repo, "f2", "broken");
    w.enqueue("f2", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("f2", "test/a");
    run(&q, 3);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Failed
    );
    assert!(wt.exists(), "the tree holds the work the branch carries");
    assert_eq!(
        git::branch_head(&w.repo, "agent/f2"),
        Some(head),
        "and the branch is not on `main`"
    );
    let notes = release_notes(&w, "merge", &m);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("resources kept"), "{}", notes[0]);
    assert!(
        notes[0].contains("carries 1 commit") && notes[0].contains("agent/f2"),
        "{}",
        notes[0]
    );
    assert!(
        notes[0].contains(&wt.display().to_string()),
        "and it says where the tree is: {}",
        notes[0]
    );
}

/// A kept tree is proved once, not on every pass: a pass with nothing moved proves none again, and a
/// target that moved is proved again. Re-proving every kept row on every two-second pass spawned
/// hundreds of `git` a pass on a queue with history.
#[test]
fn a_kept_tree_is_proved_again_only_when_a_head_it_read_moved() {
    let w = World::new("release-memo");
    let (wt, base, head) = branch(&w.repo, "f9", "broken");
    w.enqueue("f9", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("f9", "test/a");
    run(&q, 3);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Failed
    );
    let after_kept = q.proofs_run();
    assert!(after_kept > 0, "the kept tree was proved");
    run(&q, 5);
    assert_eq!(
        q.proofs_run(),
        after_kept,
        "five quiet passes proved nothing again"
    );
    // `main` moves: the proof read it, so the tree is proved once more.
    std::fs::write(w.repo.join("moved.txt"), "x\n").unwrap();
    sh(&w.repo, &["add", "moved.txt"]);
    sh(&w.repo, &["commit", "-q", "-m", "main moves"]);
    run(&q, 1);
    assert!(
        q.proofs_run() > after_kept,
        "a moved target is proved again"
    );
    let notes = release_notes(&w, "merge", &m);
    assert_eq!(notes.len(), 1, "and the keep is still said once: {notes:?}");
}

/// A pass over entries that are already on `main` is not a pass of landings: each settles as
/// `withdrawn`, at the tip it was already in, and no row records a `landed` it did not do. A
/// queue that logged the tip would read as one merge per row and per pass.
#[test]
fn entries_already_on_main_record_no_landing() {
    let w = World::new("already-on-main");
    let (wt_a, base, head_a) = branch(&w.repo, "am-a", "am-a.txt");
    w.enqueue("am-a", &wt_a, &base, &head_a);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m_a = w.accept("am-a", "test/a");
    // The project lands the first by hand before the second is even cut.
    sh(&w.repo, &["merge", "--ff-only", "agent/am-a"]);
    let base_b = w.tip();
    let (wt_b, _, head_b) = branch(&w.repo, "am-b", "am-b.txt");
    w.enqueue("am-b", &wt_b, &base_b, &head_b);
    pass_until(&q, "the second review to be claimed", || {
        w.store().review_row("am-b").unwrap().unwrap().state == ReviewState::Reviewing
    });
    let m_b = w.accept("am-b", "test/a");
    // And the second, so both rows are entries `main` already carries.
    sh(&w.repo, &["merge", "--ff-only", "agent/am-b"]);
    let tip = w.tip();
    run(&q, 3);
    for (m, head) in [(&m_a, &head_a), (&m_b, &head_b)] {
        let row = w.store().merge_row(m).unwrap().unwrap();
        assert_eq!(row.state, MergeState::Withdrawn, "{m}: {row:?}");
        assert!(
            row.landed_sha.as_deref().unwrap_or("").is_empty(),
            "`{m}` recorded a landing for a merge the queue did not do, at {head}: {row:?}"
        );
        let moves: Vec<String> = w
            .store()
            .transitions("merge", m)
            .unwrap()
            .into_iter()
            .map(|t| format!("{} {}", t.to_state, t.why))
            .collect();
        assert!(
            !moves.iter().any(|t| t.starts_with("landed")),
            "`{m}` is already on `main`, so nothing landed: {moves:?}"
        );
        assert_eq!(
            moves
                .iter()
                .filter(|t| t.contains("already on `main`"))
                .count(),
            1,
            "and it is said once, not once a pass: {moves:?}"
        );
    }
    assert_eq!(w.tip(), tip, "nothing landed, so the target did not move");
}

/// A merge row landed by hand gives its tree back too - the row settles as `withdrawn` (the
/// queue did not land it, so `landed` would claim a push that never ran), and the resources go
/// with it: the operator's `git merge --ff-only` mornings, from the merge queue's side.
#[test]
fn a_merge_row_landed_by_hand_gives_back_its_tree() {
    let w = World::new("release-byhand-merge");
    let (wt, base, head) = branch(&w.repo, "hm", "hm.txt");
    w.enqueue("hm", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("hm", "test/a");
    // The queue cannot make its landing tree, so it lands nothing; the operator does it by hand.
    let mut e = env(Arc::new(LocalGate), w.door.clone(), "a");
    Arc::get_mut(&mut e).unwrap().landing_root = Arc::new(|_| Err("no room".into()));
    let q = RepoQueue::new(w.store(), w.repo.clone(), e);
    sh(&w.repo, &["merge", "--ff-only", "agent/hm"]);
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Withdrawn
    );
    assert!(!wt.exists(), "the tree of a hand landing goes too");
    assert_eq!(git::branch_head(&w.repo, "agent/hm"), None);
    assert_eq!(release_notes(&w, "merge", &m).len(), 1);
    assert_eq!(head, w.tip(), "the tip is the hand landing's");
}

/// The sweep twice is the same as once - the second pass writes nothing, releases nothing and
/// says nothing, and the row's record keeps exactly one note.
#[test]
fn the_sweep_twice_is_the_same_as_once() {
    let w = World::new("release-twice");
    let (wt, base, head) = branch(&w.repo, "twice", "t.txt");
    sh(&w.repo, &["merge", "--ff-only", "agent/twice"]);
    w.enqueue("twice", &wt, &base, &head);
    withdraw(&w, "twice");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let once = w.store().transitions("review", "twice").unwrap().len();
    assert!(!wt.exists());
    run(&q, 3);
    let thrice = w.store().transitions("review", "twice").unwrap().len();
    assert_eq!(once, thrice, "the passes after it write nothing");
    assert_eq!(release_notes(&w, "review", "twice").len(), 1);
    assert!(
        w.door.warnings("queue_branch_kept").is_empty(),
        "and nothing was raised about a tree that was released"
    );
}

/// A row whose `worktree` names the repository itself is never removed into it - the column is text
/// somebody wrote, and the rail is what keeps a wrong row from taking a checkout with it. The branch is
/// already on `main` here, so the rail is the only thing that stops the removal.
#[test]
fn a_row_naming_the_main_checkout_is_not_removed_into_it() {
    let w = World::new("release-rail");
    let (_, base, head) = branch(&w.repo, "rail", "r.txt");
    w.enqueue("rail", &w.repo, &base, &head);
    sh(&w.repo, &["merge", "--ff-only", "agent/rail"]);
    withdraw(&w, "rail");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);

    assert!(w.repo.join("a.txt").exists(), "the checkout is still there");
    assert!(w.repo.join(".git").is_dir());
    assert_eq!(
        git::branch_head(&w.repo, "agent/rail"),
        Some(head),
        "the branch is kept with the tree that would not go"
    );
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("is not a worktree of"), "{}", said[0]);
}

// ===== The idle exit's queue half =====

/// A daemon serving a queue with a review in line is not idle; one whose only row is blocked is
/// (`busy_here`). A blocked row waits on a person, and the lease's next holder re-gates it at start -
/// so holding the daemon up for it would keep every daemon with a parked row up forever.
#[test]
fn a_queue_holds_its_daemon_up_only_while_it_has_work_in_line() {
    let dir = TempDir::new("idle-exit-queue");
    let path = dir.0.join("sessions.db");
    let store = Store::open(&path).expect("the store");
    let repo = "/the/repository";
    assert_eq!(crate::mergequeue::busy_here(&path), None, "an empty store");
    store
        .enqueue_review(
            &NewReview {
                id: "r1".into(),
                repository: repo.into(),
                target: "main".into(),
                kind: ReviewKind::Branch,
                session_id: "s-child".into(),
                branch: "topic".into(),
                worktree: None,
                base_sha: "base".into(),
                head_sha: "head".into(),
                brief: "do the work".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: "enqueued".into(),
            },
            "test",
            1,
        )
        .expect("the review row");
    assert_eq!(
        crate::mergequeue::busy_here(&path),
        None,
        "a queue nobody's lease covers is not this daemon's work"
    );
    let me = crate::mergequeue::lease::this_daemon();
    assert!(matches!(
        store
            .acquire_queue_lease(repo, me, gate::now_ms(), LEASE_TTL_MS)
            .expect("the lease"),
        LeaseOutcome::Held { .. }
    ));
    assert_eq!(
        crate::mergequeue::busy_here(&path).as_deref(),
        Some("the merge queue of /the/repository has work in line"),
        "a waiting review in a queue this daemon serves"
    );
    assert!(
        store
            .move_review(
                "r1",
                ReviewState::Waiting,
                ReviewState::Blocked,
                &Move::new("test", "raised for a person"),
                2,
            )
            .expect("the move")
    );
    assert_eq!(
        crate::mergequeue::busy_here(&path),
        None,
        "a blocked row waits on a person, not on this daemon"
    );
}

// ===== What the daemon's log says, in one line ===== The daemon started in the foreground
// writes its log to the operator's terminal, so these lines are read interleaved with the
// banner.

/// The not-a-target line is the folder's, not the repository's, and it is said once.
/// `not_targets_to_say` is the state machine: the first pass answers a line, the same set
/// answers `None`, and a repository gaining its gate answers a different one.
#[test]
fn the_not_a_target_line_is_one_line_per_pass_and_only_when_the_set_changes() {
    let dir = TempDir::new("not-target-line");
    let one = dir.0.join("one");
    let two = dir.0.join("two");
    let pairs = vec![
        (one.display().to_string(), "main".to_string()),
        (two.display().to_string(), "main".to_string()),
    ];

    let (said, line) =
        not_targets_to_say(&[], &dir.0, &pairs).expect("the first pass has something to say");
    assert_eq!(
        line,
        format!(
            "  queues: 2 repositories under {} declare no `Merge gate` — none of them is queued \
             (one, two). The section in a repository's AGENTS.md is the whole of what opts it in",
            dir.0.display()
        ),
        "one sentence for the folder, naming both — never one line per repository"
    );
    assert_eq!(
        said,
        vec![
            dir.0.join("one").display().to_string(),
            dir.0.join("two").display().to_string()
        ],
        "the set is remembered in a stable order"
    );
    assert!(
        not_targets_to_say(&said, &dir.0, &pairs).is_none(),
        "the same set, said once: the next pass says NOTHING"
    );
    assert!(
        not_targets_to_say(
            &said,
            &dir.0,
            &pairs.clone().into_iter().rev().collect::<Vec<_>>()
        )
        .is_none(),
        "and the order the pass happened to walk them in is not a change"
    );

    // A repository committed its gate: the set changed, so the line changes with it.
    let (said, line) = not_targets_to_say(&said, &dir.0, &pairs[..1])
        .expect("a set that shrank is news — it is how a reader knows to look again");
    assert_eq!(
        line,
        format!(
            "  queues: 1 repository under {} declares no `Merge gate` — one is not queued (the \
             section in its AGENTS.md is the whole of what opts a repository in; its target \
             branch is `main`)",
            dir.0.display()
        )
    );

    // And all of them did: the line says so rather than leaving the last one standing for ever.
    let (_, line) =
        not_targets_to_say(&said, &dir.0, &[]).expect("an empty set after a full one is a change");
    assert!(
        line.contains("every repository under") && line.contains("declares a `Merge gate` now"),
        "{line}"
    );
}

/// The stale-lease sweep is one line for the set - the operator's next daemon after a dead
/// one-shot logged six `gave up the lease of …` lines for six repositories of one folder.
#[test]
fn the_leases_a_pass_gave_up_are_said_in_one_line() {
    let holder = "pid 28089 is not running on this box (its heartbeat was 90 s old)".to_string();
    let stale = vec![
        ("/projects/stroppy".to_string(), holder.clone()),
        ("/projects/stroppy-conformity".to_string(), holder.clone()),
        ("/projects/stroppy-rust".to_string(), holder.clone()),
    ];
    assert_eq!(
        stale_leases_line(&stale),
        "  queues: gave up 3 stale leases (stroppy, stroppy-conformity, stroppy-rust): pid 28089 \
         is not running on this box (its heartbeat was 90 s old)"
    );
    assert_eq!(
        stale_leases_line(&stale[..1]),
        "  queues: gave up the lease of stroppy: pid 28089 is not running on this box (its \
         heartbeat was 90 s old)"
    );
    // Two holders is the case where the sentence cannot name one of them.
    let mut mixed = stale.clone();
    mixed[2].1 = "its holder on elsewhere stopped heartbeating 1200 s ago".to_string();
    let line = stale_leases_line(&mixed);
    assert!(
        line.contains("2 holders, all gone — the first was"),
        "{line}"
    );
}

/// The startup line is the supervisor's own list, so it must not contradict what the
/// supervisor examines; nothing is served until `[queue] serve` assigns it.
#[test]
fn the_serving_line_names_what_the_supervisor_will_actually_examine() {
    // One project of several - the operator's `~/Projects/stroppy-io`, in miniature. With no
    // assignment the parent folder serves nothing; `serve_subrepos` restores the old discovery.
    let dir = TempDir::new("serving-line");
    let _a = repo_with_agents(&dir.0, "stroppy", Some(GATE_MD));
    let _b = repo_with_agents(&dir.0, "stroppy-contrib", Some(GATE_MD));
    let line = crate::mergequeue::serving_line(&dir.0);
    assert!(
        line.contains("serves no queue (the folder is not a repository)"),
        "{line}"
    );
    assert!(
        crate::mergequeue::assigned_repositories(
            &dir.0,
            &crate::mergequeue::settings::QueueSettings::default()
        )
        .is_empty(),
        "nothing assigned by default"
    );
    std::fs::write(
        dir.0.join("leticode.toml"),
        "[queue]\nserve_subrepos = true\n",
    )
    .unwrap();
    let settings = crate::mergequeue::settings::for_repository(&dir.0).unwrap();
    assert_eq!(
        crate::mergequeue::assigned_repositories(&dir.0, &settings).len(),
        2,
        "the opt-in assigns both of the folder's repositories"
    );
    let line = crate::mergequeue::serving_line(&dir.0);
    assert_eq!(
        line,
        "  queues: serving the 2 repositories assigned to this daemon, when it can take each \
         one's lease: stroppy, stroppy-contrib"
            .to_string(),
        "the line counts and names them"
    );
    assert!(
        line.contains("stroppy, stroppy-contrib") && !line.contains("serves no queue"),
        "the line names them: {line}"
    );

    // One checkout with nothing configured serves no queue; `serve = ["."]` assigns it.
    let single = TempDir::new("serving-line-one");
    let repo = repo(&single.0);
    let line = crate::mergequeue::serving_line(&repo);
    assert!(
        line.contains("serves no queue (no repository is assigned to this daemon)"),
        "{line}"
    );
    std::fs::write(repo.join("leticode.toml"), "[queue]\nserve = [\".\"]\n").unwrap();
    assert_eq!(
        crate::mergequeue::serving_line(&repo),
        format!(
            "  queues: serving the repository {} when this daemon can take its lease",
            repo.display()
        )
    );

    // A folder of unrelated checkouts serves exactly the path its assignment names.
    let loose = TempDir::new("serving-line-loose");
    for name in ["x", "y"] {
        let r = loose.0.join(name);
        std::fs::create_dir_all(&r).unwrap();
        sh(&r, &["init", "-q", "-b", "main"]);
    }
    let line = crate::mergequeue::serving_line(&loose.0);
    assert!(
        line.contains("serves no queue (the folder is not a repository)"),
        "{line}"
    );
    std::fs::write(loose.0.join("leticode.toml"), "[queue]\nserve = [\"x\"]\n").unwrap();
    let x = std::fs::canonicalize(loose.0.join("x")).unwrap();
    assert_eq!(
        crate::mergequeue::serving_line(&loose.0),
        format!(
            "  queues: serving the repository {} when this daemon can take its lease",
            x.display()
        )
    );
}

/// A one-shot serves no queue - it claimed six leases for one prompt and the
/// operator's next daemon had to give them all up. The flag is `cfg.serve_queues`, and the
/// daemon's log says which of the two causes took it away.
#[test]
fn a_one_shot_takes_no_lease() {
    let dir = TempDir::new("oneshot-no-queue");
    let repo = repo(&dir.0);
    let db = dir.0.join("sessions.db");
    let mut cfg = crate::config::Config::for_this_box(&dir.0);
    cfg.store = Some(db.clone());
    cfg.workspace = repo.clone();
    // The daemon's own rule, from `cli::run`: a run of steps is a one-shot and serves no queue.
    cfg.one_shot = true;
    cfg.serve_queues = false;
    let stop = Arc::new(AtomicBool::new(false));
    let handle = crate::mergequeue::spawn_for(
        &cfg,
        stop.clone(),
        letibot_sessionlog::registry::Registry::new(),
        Arc::new(letibot_tools::builtins::verdict::ReviewDesk::new()),
        Arc::new(crate::mergequeue::review::claude::Runs::new()),
    );
    assert!(
        handle.is_none(),
        "no supervisor thread at all, so no lease can be claimed"
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let store = Store::open(&db).unwrap();
    assert!(
        store.queue_leases().unwrap().is_empty(),
        "and nothing in the store's lease table: {:?}",
        store.queue_leases().unwrap()
    );
}

// ===== The invariant: the COMMITS decide, never the row's state =====

/// A `blocked` landing whose branch is not merged keeps everything, and the sweep removes
/// nothing `blocked` is still the merge queue's business ([`MergeState::is_open`]), so the
/// sweep does not look at the row at all - and it is the state a person's `/queue restart`
#[test]
fn a_blocked_landings_branch_and_tree_are_never_released() {
    let w = World::new("invariant-blocked");
    let (wt, base, head) = branch(&w.repo, "blk", "blk.txt");
    // A build cache in the tree, so "nothing was released" covers the caches too.
    std::fs::write(w.repo.join(".git/info/exclude"), "target/\n").unwrap();
    std::fs::create_dir_all(wt.join("target/debug")).unwrap();
    std::fs::write(wt.join("target/debug/blob"), vec![b'x'; 4096]).unwrap();
    w.enqueue("blk", &wt, &base, &head);
    let green = w.worker(Arc::new(GreenGate), "a");
    run(&green, 1);
    let m = w.accept("blk", "test/a");
    // A gate that cannot judge the branch: the landing parks as `blocked`.
    let blocked = {
        let env = env(Arc::new(KilledAtCapGate), w.door.clone(), "a");
        RepoQueue::new(w.store(), w.repo.clone(), env)
    };
    run(&blocked, 1);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Blocked,
        "the landing is blocked, which is the case the work has to survive"
    );
    assert_ne!(w.tip(), head, "and its commits are NOT on the target");
    run(&blocked, 3);

    assert!(wt.exists(), "the worktree stays: {}", wt.display());
    assert!(
        wt.join("target/debug/blob").exists(),
        "and the build cache inside it"
    );
    assert_eq!(
        git::branch_head(&w.repo, "agent/blk"),
        Some(head),
        "and the ref, which is the only copy of the work"
    );
    assert!(
        release_notes(&w, "merge", &m).is_empty() && release_notes(&w, "review", "blk").is_empty(),
        "and the sweep said nothing, because it touched nothing"
    );
    assert!(w.door.warnings("queue_branch_kept").is_empty());
}

/// A landed row gives its resources back - the one case where the proof says the commits are on
/// the target, so the branch and its tree go and the record keeps `landed_sha`.
#[test]
fn a_landed_row_releases_its_branch_and_its_tree() {
    let w = World::new("invariant-landed");
    let (wt, base, head) = branch(&w.repo, "lan", "lan.txt");
    w.enqueue("lan", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("lan", "test/a");
    run(&q, 3);

    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    let landed = row
        .landed_sha
        .clone()
        .expect("the row keeps the sha it landed");
    assert!(
        git::is_ancestor(&w.repo, &landed, "main").unwrap(),
        "and that sha is on the target"
    );
    assert!(!wt.exists(), "the tree is released");
    assert_eq!(
        git::branch_head(&w.repo, "agent/lan"),
        None,
        "and so is the ref"
    );
}

/// An `approved` row whose landing was taken out keeps an unmerged branch - `approved` is the
/// REVIEW queue's terminal and says nothing about the target, and a person's withdrawal of the
/// landing (`d rm`, which keeps the branch and its worktree) is not permission either.
#[test]
fn an_approved_row_whose_landing_was_taken_out_keeps_an_unmerged_branch() {
    let w = World::new("invariant-approved");
    let (wt, base, head) = branch(&w.repo, "app", "app.txt");
    w.enqueue("app", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("app", "test/a");
    // The operator takes the landing out, as the `d rm` verb does - the review row stays approved.
    assert!(
        w.store()
            .move_merge(
                &m,
                MergeState::Queued,
                MergeState::Withdrawn,
                &Move::new(
                    "operator:s-op",
                    "withdrawn by the operator; the branch and its worktree stay"
                ),
                gate::now_ms(),
            )
            .unwrap()
    );
    assert_eq!(
        w.store().review_row("app").unwrap().unwrap().state,
        ReviewState::Approved
    );
    run(&q, 3);

    assert!(wt.exists(), "the tree stays");
    assert_eq!(
        git::branch_head(&w.repo, "agent/app"),
        Some(head),
        "and the ref, whose commits are not on the target"
    );
    let notes = release_notes(&w, "review", "app");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("resources kept"), "{}", notes[0]);
    assert!(notes[0].contains("carries 1 commit"), "{}", notes[0]);
}

/// A withdrawn row keeps the ref of a branch that is not on the target - the operator's veto is
/// not permission, whatever the `d rm` verb's own words promise about the tree: only *merged* is.
#[test]
fn a_withdrawn_row_keeps_the_ref_of_a_branch_that_is_not_on_the_target() {
    let w = World::new("invariant-withdrawn");
    let (wt, base, head) = branch(&w.repo, "wd", "wd.txt");
    w.enqueue("wd", &wt, &base, &head);
    withdraw(&w, "wd");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);

    assert_eq!(
        git::branch_head(&w.repo, "agent/wd"),
        Some(head),
        "the ref survives the withdrawal"
    );
    assert!(wt.exists(), "and so does the tree it is worked in");
    let notes = release_notes(&w, "review", "wd");
    assert_eq!(notes.len(), 1, "said once: {notes:?}");
    assert!(notes[0].starts_with("resources kept"), "{}", notes[0]);
}

/// The invariant, end to end: plant a branch with one unmerged commit, put a terminal row
/// of each kind on it, run the sweep over and over, and the ref still resolves to that
/// commit. *Nothing in the queue may delete a ref whose commits are not on the target.*
#[test]
fn the_sweep_never_deletes_a_ref_whose_commits_are_not_on_the_target() {
    let w = World::new("invariant-every-row");
    let q = w.worker(Arc::new(LocalGate), "a");
    // One branch, one commit that the target does not have, named by four terminal rows.
    let (wt, base, head) = branch(&w.repo, "inv", "inv.txt");
    assert_ne!(w.tip(), head);
    w.enqueue("inv", &wt, &base, &head);
    run(&q, 1);
    let m = w.accept("inv", "test/a");
    assert!(
        w.store()
            .move_merge(
                &m,
                MergeState::Queued,
                MergeState::Failed,
                &Move::new("test/a", "the gate was red"),
                gate::now_ms(),
            )
            .unwrap()
    );
    withdraw(&w, "inv");
    for _ in 0..4 {
        run(&q, 1);
    }

    let sha = sh(&w.repo, &["rev-parse", "--verify", "refs/heads/agent/inv"]);
    assert_eq!(
        sha, head,
        "the ref still resolves, and to the unmerged commit"
    );
    assert!(
        !git::is_ancestor(&w.repo, &head, "main").unwrap(),
        "and it is still not on the target"
    );
    assert!(wt.exists(), "the tree it is worked in is still there");
    assert_eq!(
        git::rev_parse(&w.repo, &format!("{head}^{{commit}}")),
        Some(head.clone()),
        "the commit is still reachable by its ref"
    );
}

/// A tree whose own `HEAD` is not on the target is kept even when the row's branch is.
/// `settle_tree` must not prove only the row's BRANCH and then remove the worktree whole, since a tree can hold
/// a commit no ref of the row names. git`'s reflog.
#[test]
fn a_tree_whose_own_head_is_not_on_the_target_is_kept_and_says_so() {
    let w = World::new("invariant-tree-head");
    let (wt, base, head) = branch(&w.repo, "det", "det.txt");
    // The branch lands by hand, so the sweep's proof about the REF says *may go* …
    sh(&w.repo, &["merge", "--ff-only", "agent/det"]);
    assert_eq!(w.tip(), head);
    // … and the tree then gets a commit that no ref holds, on a detached HEAD.
    sh(&wt, &["checkout", "--detach", "HEAD"]);
    let extra = commit(
        &wt,
        "later.txt",
        "not on any branch\n",
        "work after the landing",
    );
    assert_eq!(git::branch_head(&w.repo, "agent/extra"), None);
    w.enqueue("det", &wt, &base, &head);
    withdraw(&w, "det");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);

    assert!(wt.exists(), "the tree holds a commit no ref does");
    assert_eq!(
        git::head_of(&wt).unwrap(),
        extra,
        "and it is still the commit that was made in it"
    );
    assert_eq!(
        git::branch_head(&w.repo, "agent/det"),
        Some(head),
        "and the branch stays WITH the tree: one tree is one decision, and the branch is where \
         that tree's work would go"
    );
    let notes = release_notes(&w, "review", "det");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("resources kept"), "{}", notes[0]);
    assert!(
        notes[0].contains("HEAD") && notes[0].contains("carries 1 commit"),
        "the note says which proof refused it: {}",
        notes[0]
    );
    assert!(
        notes[0].contains(&wt.display().to_string()),
        "and where the tree is: {}",
        notes[0]
    );
}

/// A landing the target was rewritten past keeps the branch - the second ref-deleting path
/// `landed`, proved too. `landed_sha` IS the proof - while that sha is still on the target
/// and the window is not zero
#[test]
fn a_landing_the_target_was_rewritten_past_keeps_the_branch() {
    /// Green, and it puts the target back while the landing's INSTALL step runs.
    struct RewritesTheTargetAtInstall {
        repo: PathBuf,
        to: String,
    }
    impl GateRunner for RewritesTheTargetAtInstall {
        fn run(&self, _wt: &Path, steps: &[String], _ctl: &GateControl) -> GateRun {
            if steps.iter().any(|s| s.contains(gate::INSTALL_MARK)) {
                sh(&self.repo, &["reset", "--hard", &self.to]);
            }
            GateRun {
                steps: steps
                    .iter()
                    .map(|s| letibot_tokencore::store::MergeGateStep {
                        command: s.clone(),
                        outcome: letibot_tokencore::store::MergeGateOutcome::Passed,
                        output: String::new(),
                        started_ms: gate::now_ms(),
                        elapsed_ms: 0,
                    })
                    .collect(),
                verdict: GateVerdict::Passed,
            }
        }
    }

    let w = World::new("landed-rewritten");
    // An origin to push to: the install step runs only after a push, and the window this test is
    // about is the install.
    let origin = w.dir.0.join("origin.git");
    sh(
        &w.dir.0,
        &["init", "-q", "--bare", &origin.to_string_lossy()],
    );
    sh(
        &w.repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    sh(&w.repo, &["push", "-q", "origin", "main"]);
    // An install step, so the landing reaches `landed` through a second gate: that is the window.
    std::fs::write(
        w.repo.join("AGENTS.md"),
        format!(
            "## Merge gate\n\n```sh\ntest ! -f broken\ntrue # {}\n```\n",
            gate::INSTALL_MARK
        ),
    )
    .unwrap();
    sh(&w.repo, &["commit", "-q", "-am", "an install step"]);
    let before = w.tip();
    let (wt, base, head) = branch(&w.repo, "rw", "rw.txt");
    w.enqueue("rw", &wt, &base, &head);
    let q = w.worker(
        Arc::new(RewritesTheTargetAtInstall {
            repo: w.repo.clone(),
            to: before.clone(),
        }),
        "a",
    );
    run(&q, 1);
    let m = w.accept("rw", "test/a");
    run(&q, 3);

    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert_eq!(w.tip(), before, "the target was put back under the landing");
    let landed = row.landed_sha.clone().expect("the row keeps its sha");
    assert!(
        !git::is_ancestor(&w.repo, &landed, "main").unwrap(),
        "and that sha is not on it any more"
    );
    assert_eq!(
        git::branch_head(&w.repo, "agent/rw"),
        Some(head),
        "so the branch is the only copy of the work, and it is kept"
    );
    let said = w.door.warnings("queue_branch_kept");
    assert_eq!(said.len(), 1, "and a person is told: {said:?}");
    assert!(said[0].contains("agent/rw"), "{}", said[0]);
}

/// A proof that cannot be taken keeps the branch and says why - a target git cannot name is not
/// a target the branch is on.
#[test]
fn a_target_that_cannot_be_named_keeps_the_branch_and_says_why() {
    let w = World::new("invariant-no-target");
    let (wt, base, head) = branch(&w.repo, "nt", "nt.txt");
    w.enqueue("nt", &wt, &base, &head);
    withdraw(&w, "nt");
    // The row names a target this repository does not have.
    w.store()
        .enqueue_review(
            &NewReview {
                id: "nt2".into(),
                repository: w.key(),
                target: "trunk".into(),
                kind: ReviewKind::Branch,
                session_id: "s-nt2".into(),
                branch: "agent/nt".into(),
                worktree: Some(wt.display().to_string()),
                base_sha: base.clone(),
                head_sha: head.clone(),
                brief: "do nt".into(),
                priority: MergePriority::Subagent,
                fixes: None,
                evidence: "enqueued".into(),
            },
            "test",
            gate::now_ms(),
        )
        .unwrap();
    withdraw(&w, "nt2");
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 2);

    assert_eq!(git::branch_head(&w.repo, "agent/nt"), Some(head.clone()));
    assert!(wt.exists());
    let notes = release_notes(&w, "review", "nt2");
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].starts_with("resources kept"), "{}", notes[0]);
    assert!(
        notes[0].contains("trunk") && notes[0].contains("cannot be named"),
        "the note names the target it could not read: {}",
        notes[0]
    );
}

// ===== The train (`[queue] gate_train`) =====

/// The settings a project that batches its gate writes.
fn train_of(n: usize) -> QueueSettings {
    QueueSettings {
        gate_train: n,
        ..Default::default()
    }
}

/// Claim a review by hand - the move `review_upkeep` makes, so a test can approve every branch
/// BEFORE a pass runs. A pass in between would land a train of whatever had been approved so far.
fn claim(w: &World, id: &str) {
    let s = w.store();
    let r = s.review_row(id).unwrap().unwrap();
    assert_eq!(r.state, ReviewState::Waiting, "{r:?}");
    let head = git::branch_head(&w.repo, &r.branch).expect("the branch is there");
    assert!(
        s.move_review(
            &r.id,
            ReviewState::Waiting,
            ReviewState::Reviewing,
            &Move::new("test/a", "claimed for review")
                .set("owner", "test/a")
                .set("head_sha", head),
            gate::now_ms(),
        )
        .unwrap()
    );
}

/// Three branches, each one file, each cut from `main`, all approved - and no pass has run.
fn three_approved(w: &World) -> Vec<String> {
    let mut ids = Vec::new();
    for name in ["one", "two", "three"] {
        let (wt, base, head) = branch(&w.repo, name, &format!("{name}.txt"));
        w.enqueue(name, &wt, &base, &head);
        claim(w, name);
        ids.push(w.accept(name, "test/a"));
    }
    ids
}

/// A gate that remembers which tree each run judged - the count is the point: a train is ONE
/// run for several branches.
struct Counting {
    judged: Arc<Mutex<Vec<String>>>,
    inner: Arc<dyn GateRunner>,
}

impl Counting {
    fn new() -> Self {
        Counting {
            judged: Arc::new(Mutex::new(Vec::new())),
            inner: Arc::new(LocalGate),
        }
    }
    fn runs(&self) -> Vec<String> {
        self.judged.lock().unwrap().clone()
    }
}

impl GateRunner for Counting {
    fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        let head = git::head_of(wt).unwrap_or_default();
        self.judged.lock().unwrap().push(head);
        self.inner.run(wt, steps, ctl)
    }
    fn name(&self) -> String {
        "counting (test)".into()
    }
}

/// One gate for three branches, and the target moves once per landing.
#[test]
fn a_train_of_three_green_branches_lands_three_commits_with_one_gate() {
    let w = World::new("train-green");
    let before = w.tip();
    let gate = Arc::new(Counting::new());
    let q = w.worker_with(gate.clone(), "a", train_of(3));
    let ms = three_approved(&w);
    run(&q, 2);

    // Every row landed, and each says which train it rode in and where.
    let mut shas = Vec::new();
    for (i, m) in ms.iter().enumerate() {
        let row = w.store().merge_row(m).unwrap().unwrap();
        assert_eq!(row.state, MergeState::Landed, "car {i}: {row:?}");
        assert!(row.evidence.contains("in a train of 3"), "{}", row.evidence);
        assert!(
            row.evidence.contains(&format!("(car {})", i + 1)),
            "{}",
            row.evidence
        );
        assert!(
            !row.gate_steps.is_empty(),
            "the one gate's steps are on every row"
        );
        shas.push(row.landed_sha.clone().expect("a landed row keeps its sha"));
    }
    // The target moved once per car - each row's `landed_sha` is the tip at its own landing
    // so a bisect over the train walks three commits and each names the branch that made it.
    let tip = w.tip();
    assert_eq!(shas[2], tip, "the last car is the tip");
    assert_eq!(sh(&w.repo, &["rev-parse", "main~1"]), shas[1]);
    assert_eq!(sh(&w.repo, &["rev-parse", "main~2"]), shas[0]);
    assert_eq!(
        sh(&w.repo, &["rev-parse", "main~3"]),
        before,
        "three commits, one per branch"
    );
    // One gate ran on the train's tree - and one more for the target's own health, which is
    // what any landing waits for.
    let runs = gate.runs();
    assert_eq!(
        runs.len(),
        2,
        "one gate of the tip and one of the train: {runs:?}"
    );
    assert_eq!(runs[1], tip, "the train's gate judged the final tree");
    // The branches are retired, the tree is green at the last car, and the operator's checkout
    // followed every landing (not only the last).
    for name in ["one", "two", "three"] {
        assert!(
            git::branch_head(&w.repo, &format!("agent/{name}")).is_none(),
            "`agent/{name}` is retired"
        );
    }
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Green);
    assert_eq!(h.sha, tip);
    assert_eq!(
        sh(&w.repo, &["status", "--porcelain"]),
        "",
        "the operator's checkout followed every landing"
    );
    assert!(w.repo.join("one.txt").exists() && w.repo.join("three.txt").exists());
}

/// Three approved branches with `agent/bad` at `bad_at`, enqueued in that order.
fn three_with_a_bad_one(w: &World, bad_at: usize) -> Vec<String> {
    let mut ms = Vec::new();
    for i in 0..3 {
        let (name, file) = if i == bad_at {
            ("bad".to_string(), "broken".to_string())
        } else {
            (format!("ok{i}"), format!("ok{i}.txt"))
        };
        let (wt, base, head) = branch(&w.repo, &name, &file);
        w.enqueue(&name, &wt, &base, &head);
        claim(w, &name);
        ms.push(w.accept(&name, "test/a"));
    }
    ms
}

/// Passes until `done` holds, waiting out each gate. A gate is a shell, so the ceiling is this
/// file's own serve budget rather than a count of passes; it is a hang detector, not a claim.
fn until(q: &RepoQueue, done: impl Fn() -> bool) {
    let stop = AtomicBool::new(false);
    let found = crate::testing::wait_until(SERVE_BUDGET, || {
        if done() {
            return true;
        }
        q.pass(&stop).unwrap();
        false
    });
    assert!(found, "the queue never got there");
}

/// A red train lands nothing and leaves the target where it was. Its rows go back in line as
/// two halves of a bisection, first half first, with the red gate's steps on every row.
#[test]
fn a_red_train_lands_nothing_and_goes_back_in_line_as_two_halves() {
    let w = World::new("train-red");
    let before = w.tip();
    let gate = Arc::new(Counting::new());
    let q = w.worker_with(gate.clone(), "a", train_of(3));
    let ms = three_with_a_bad_one(&w, 2);
    let back = |m: &String| {
        w.store()
            .transitions("merge", m)
            .unwrap()
            .into_iter()
            .find(|t| t.to_state == "queued" && t.why.starts_with(TRAIN_SPLIT))
    };
    until(&q, || ms.iter().all(|m| back(m).is_some()));
    assert_eq!(
        w.tip(),
        before,
        "a red train is caught before the target moves"
    );
    assert!(!w.repo.join("ok0.txt").exists());
    let halves: Vec<String> = ms
        .iter()
        .map(|m| half_of(&back(m).unwrap().why).expect("a half tag"))
        .collect();
    assert!(
        halves[0].ends_with(":a") && halves[1] == halves[0],
        "{halves:?}"
    );
    assert!(halves[2].ends_with(":b"), "{halves:?}");
    assert!(back(&ms[2]).unwrap().why.contains("agent/bad"));
    // The review rows are untouched, and no review row is filed for the train itself.
    for id in ["ok0", "ok1", "bad"] {
        let r = w.store().review_row(id).unwrap().unwrap();
        assert_eq!(r.state, ReviewState::Approved, "{r:?}");
    }
    assert!(
        !w.store()
            .review_rows(Some(&w.key()))
            .unwrap()
            .iter()
            .any(|r| r.id.starts_with("train-")),
        "the bisection finds the branch; nobody is asked to"
    );
    let said = w.door.warnings("merge_failed");
    assert!(
        said[0].contains("bisected") && said[0].contains("agent/bad"),
        "{said:?}"
    );
}

/// Wherever the bad branch is in a train of three, it is parked `failed` within
/// log2(3)+1 gate runs after the red train, and the other two land.
#[test]
fn a_bad_branch_in_a_train_is_found_by_bisection_and_the_rest_land() {
    for bad_at in 0..3 {
        let w = World::new(&format!("train-bisect-{bad_at}"));
        let gate = Arc::new(Counting::new());
        let q = w.worker_with(gate.clone(), "a", train_of(3));
        let ms = three_with_a_bad_one(&w, bad_at);
        let state = |m: &String| w.store().merge_row(m).unwrap().unwrap().state;
        until(&q, || state(&ms[bad_at]) == MergeState::Failed);
        // The tip's gate and the red train's come first.
        let extra = gate.runs().len() - 2;
        assert!(
            extra as f64 <= 3f64.log2() + 1.0,
            "bad at {bad_at}: {extra} gates after the red train: {:?}",
            gate.runs()
        );
        until(&q, || {
            ms.iter()
                .enumerate()
                .all(|(i, m)| i == bad_at || state(m) == MergeState::Landed)
        });
        assert_eq!(state(&ms[bad_at]), MergeState::Failed);
        assert!(!w.repo.join("broken").exists(), "bad at {bad_at}");
        for i in (0..3).filter(|i| *i != bad_at) {
            assert!(
                w.repo.join(format!("ok{i}.txt")).exists(),
                "bad at {bad_at}"
            );
        }
        let failed = w.store().merge_row(&ms[bad_at]).unwrap().unwrap();
        assert!(
            !failed.gate_steps.is_empty(),
            "the red steps ride with it: {failed:?}"
        );
    }
}

/// A stacked pair is ordered parent-first, whatever the clock says: the child's recorded base
/// is the parent's head, so the child is rebased after it - rebasing the child first would replay
/// it without the commit it was cut from.
#[test]
fn a_stacked_pair_is_ordered_parent_first() {
    let w = World::new("train-stacked");
    let before = w.tip();
    let (wt_p, base_p, head_p) = branch(&w.repo, "parent", "parent.txt");
    // The child is cut from the PARENT's branch, not from main.
    let wt_c = w.dir.0.join("wt-child");
    sh(
        &w.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "agent/child",
            &wt_c.to_string_lossy(),
            "agent/parent",
        ],
    );
    let head_c = commit(&wt_c, "child.txt", "child\n", "child work");
    // The child is approved FIRST, so the clock alone would put it first.
    w.enqueue("child", &wt_c, &head_p, &head_c);
    claim(&w, "child");
    let m_c = w.accept("child", "test/a");
    w.enqueue("parent", &wt_p, &base_p, &head_p);
    claim(&w, "parent");
    let m_p = w.accept("parent", "test/a");
    assert!(
        w.store().merge_row(&m_c).unwrap().unwrap().created_ms
            <= w.store().merge_row(&m_p).unwrap().unwrap().created_ms,
        "the premise: the child is not later in the queue's clock"
    );

    let gate = Arc::new(Counting::new());
    let q = w.worker_with(gate.clone(), "a", train_of(2));
    run(&q, 2);

    let p = w.store().merge_row(&m_p).unwrap().unwrap();
    let c = w.store().merge_row(&m_c).unwrap().unwrap();
    assert_eq!(p.state, MergeState::Landed, "{p:?}");
    assert_eq!(c.state, MergeState::Landed, "{c:?}");
    // The parent is the first commit and the child the second.
    assert_eq!(
        sh(&w.repo, &["rev-parse", "main~1"]),
        p.landed_sha.clone().unwrap(),
        "the parent landed first"
    );
    assert_eq!(w.tip(), c.landed_sha.clone().unwrap());
    assert_eq!(sh(&w.repo, &["rev-parse", "main~2"]), before);
    assert!(
        w.repo.join("parent.txt").exists() && w.repo.join("child.txt").exists(),
        "both changes are on the target"
    );
    assert_eq!(
        gate.runs().len(),
        2,
        "one gate of the tip and one of the pair: {:?}",
        gate.runs()
    );
}

/// `gate_train = 1` is the queue that never had a train - one gate per branch, one landing
/// each, and no sentence about a train. The default path, bit for bit.
#[test]
fn a_gate_train_of_one_gates_every_branch_on_its_own() {
    let w = World::new("train-one");
    let before = w.tip();
    assert_eq!(
        QueueSettings::default().gate_train,
        1,
        "the default is today's behaviour"
    );
    let gate = Arc::new(Counting::new());
    let q = w.worker_with(gate.clone(), "a", QueueSettings::default());
    let ms = three_approved(&w);
    run(&q, 4);

    for (i, m) in ms.iter().enumerate() {
        let row = w.store().merge_row(m).unwrap().unwrap();
        assert_eq!(row.state, MergeState::Landed, "row {i}: {row:?}");
        assert!(
            !row.evidence.contains("in a train of"),
            "a lone landing's sentence, as it always was: {}",
            row.evidence
        );
    }
    // One gate of the tip, then one per branch: three landings, three gates.
    assert_eq!(gate.runs().len(), 4, "{:?}", gate.runs());
    assert_eq!(
        sh(&w.repo, &["rev-parse", "main~2"]),
        w.store()
            .merge_row(&ms[0])
            .unwrap()
            .unwrap()
            .landed_sha
            .unwrap_or_default(),
        "and each landing is its own commit"
    );
    assert_eq!(sh(&w.repo, &["rev-parse", "main~3"]), before);
}

/// A train of one is not a train - one approved branch takes the single path, bit for bit
/// even when the project asked for a train of three.
#[test]
fn one_approved_branch_takes_the_single_path_even_with_a_train_of_three() {
    let w = World::new("train-lone");
    let gate = Arc::new(Counting::new());
    let q = w.worker_with(gate.clone(), "a", train_of(3));
    let (wt, base, head) = branch(&w.repo, "lone", "lone.txt");
    w.enqueue("lone", &wt, &base, &head);
    claim(&w, "lone");
    let m = w.accept("lone", "test/a");
    run(&q, 2);

    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Landed, "{row:?}");
    assert!(!row.evidence.contains("in a train of"), "{}", row.evidence);
    assert_eq!(gate.runs().len(), 2, "{:?}", gate.runs());
}

/// A store error on the lease heartbeat is a refusal to land, never "held".
#[test]
fn a_lease_that_cannot_be_confirmed_refuses_to_land() {
    let w = World::new("lease-error");
    let q = w.worker(Arc::new(GreenGate), "a");
    assert_eq!(q.lease_refusal(), None, "a held lease lands");
    w.store()
        .connection()
        .execute("ALTER TABLE queue_lease RENAME TO queue_lease_gone", [])
        .unwrap();
    let why = q.lease_refusal().expect("a store error refuses");
    assert!(why.contains("could not be confirmed"), "{why}");
}

/// The target moves while a train's gate runs: the target lands nothing of the train, and every
/// car goes back in line. It is never left on an intermediate tip the gate did not judge.
#[test]
fn a_train_whose_target_moved_lands_nothing_and_requeues_every_car() {
    struct HandCommitDuringTrainGate {
        repo: PathBuf,
        done: Mutex<bool>,
    }
    impl GateRunner for HandCommitDuringTrainGate {
        fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
            let mut done = self.done.lock().unwrap();
            if wt.join("three.txt").exists() && !*done {
                *done = true;
                commit(&self.repo, "hand.txt", "by hand\n", "a hand commit");
            }
            GreenGate.run(wt, steps, ctl)
        }
    }
    let w = World::new("train-moved");
    let q = w.worker_with(
        Arc::new(HandCommitDuringTrainGate {
            repo: w.repo.clone(),
            done: Mutex::new(false),
        }),
        "a",
        train_of(3),
    );
    let ms = three_approved(&w);
    run(&q, 2);
    // The failed swap moved nothing, so the one landing the reflog holds is the retry's, and
    // it carries all three cars on top of the hand commit.
    assert_eq!(
        sh(&w.repo, &["reflog", "show", "main"])
            .matches("letibot merge queue: land")
            .count(),
        1,
        "one move of the target for the whole train"
    );
    assert_eq!(
        sh(&w.repo, &["log", "--format=%s", "-5", "main"]),
        "work on three\nwork on two\nwork on one\na hand commit\nbase"
    );
    for m in &ms {
        let back = w
            .store()
            .transitions("merge", m)
            .unwrap()
            .into_iter()
            .find(|t| t.from_state.as_deref() == Some("gating") && t.to_state != "gating")
            .expect("every car left gating");
        assert_eq!(back.to_state, "queued", "{back:?}");
        assert!(
            back.why.contains("Nothing of the train landed"),
            "{}",
            back.why
        );
    }
}

/// The queue's in-use rules read the process table it was handed, never the box's live `/proc`: a
/// container runtime or a reviewer's `sleep` sitting somewhere cannot decide a fixture's tree, and
/// a process the fixture names does.
#[test]
fn the_queues_process_table_is_the_one_the_worker_was_handed() {
    let w = World::new("proc-root");
    let (wt, _base, _head) = branch(&w.repo, "one", "one.txt");
    let q = w.worker(Arc::new(LocalGate), "a");
    assert_eq!(q.here().proc_root, w.proc_root(), "the fixture's own table");
    assert_eq!(
        letibot_tools::lifecycle::in_use::why_kept(&wt, None, &q.here()),
        None,
        "nothing sits in the tree"
    );
    // One process, as `/proc` describes it: a `comm` and a `cwd` link into the tree.
    let pid = 4_242_u32;
    let entry = w.proc_root().join(pid.to_string());
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("comm"), "runc:[2:INIT]\n").unwrap();
    std::os::unix::fs::symlink(&wt, entry.join("cwd")).unwrap();
    let why = letibot_tools::lifecycle::in_use::why_kept(&wt, None, &q.here())
        .expect("a process the fixture names keeps the tree");
    assert!(why.contains(&pid.to_string()), "{why}");
}

/// A landing undone because the operator's checkout could not follow leaves the target's reflog as
/// it was. The rebase reads reflog entries as bases, so an entry naming the undone commit would make
/// the branch read as carrying nothing of its own when it comes back in line.
#[test]
fn an_undone_landing_is_not_left_in_the_targets_reflog() {
    let w = World::new("undo-reflog");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept("one", "test/a");
    let tip = w.tip();
    // An uncommitted change in the operator's checkout, in the file the landing touches: the
    // checkout refuses to follow, so the landing is undone.
    std::fs::write(w.repo.join("one.txt"), "mine\n").unwrap();

    run(&q, 2);

    let row = w.store().merge_row(&m).unwrap().unwrap();
    assert_eq!(row.state, MergeState::Blocked, "{row:?}");
    assert_eq!(w.tip(), tip, "the target is where it was before the gate");
    for sha in sh(&w.repo, &["reflog", "show", "--format=%H", "main"]).lines() {
        assert!(
            git::is_ancestor(&w.repo, sha, "main").unwrap_or(false),
            "the reflog names {sha}, which is not on `main`: an undone landing left as a base"
        );
    }
}

/// A gate step that runs a `firecode_only` program is named, through a script it calls too, and a
/// step that runs none is not.
#[test]
fn a_firecode_only_step_is_found_through_its_script() {
    // The project's `[boundary]` is joined with the user's file, found through `$XDG_CONFIG_HOME`,
    // which a test that moves it may point at a file that does not parse.
    let _env = letibot_testenv::EnvGuard::lock();
    let dir = TempDir::new("firecode-only-step");
    std::fs::write(
        dir.0.join("leticode.toml"),
        "[boundary]\nfirecode_only = [\"npm\"]\n",
    )
    .unwrap();
    std::fs::write(dir.0.join("build.sh"), "set -e\nnpm ci\n").unwrap();
    let plain = vec!["cargo test".to_string()];
    assert_eq!(firecode_only_step(&dir.0, &plain), None);
    let direct = vec!["cargo test".to_string(), "npm run build".to_string()];
    assert!(
        firecode_only_step(&dir.0, &direct).is_some_and(|w| w.contains("npm run build")),
        "{:?}",
        firecode_only_step(&dir.0, &direct)
    );
    let wrapped = vec!["sh build.sh".to_string()];
    assert!(firecode_only_step(&dir.0, &wrapped).is_some());
}

// ===== The session that asked for a gate is woken with its verdict =====

/// The whole of what a session that enqueued a branch needed: instead of polling `queue status`
/// for its verdict, one row arrives - once, in the session that asked.
#[test]
fn a_verdict_on_an_enqueued_branch_wakes_its_session_once() {
    let w = World::new("wake-enqueue");
    branch(&w.repo, "one", "one.txt");
    let row = crate::mergequeue::enqueue::enqueue_branch(
        &w.store(),
        &w.repo,
        "agent/one",
        None,
        "wire the thing",
        "s-one",
        false,
        gate::now_ms(),
    )
    .expect("queued");
    *w.door.live.lock().unwrap() = vec!["s-one".to_string()];

    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept(&row.id, "test/a");
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Landed
    );

    let told = w.door.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "one verdict, one row: {told:?}");
    assert_eq!(told[0].0, "s-one");
    assert!(
        told[0].1.starts_with("[queue] the gate of row `"),
        "{}",
        told[0].1
    );
    assert!(told[0].1.contains(" is landed: "), "{}", told[0].1);
    assert!(
        told[0].1.ends_with("; queue status for the evidence"),
        "{}",
        told[0].1
    );
    assert!(told[0].1.contains(" at "), "the sha judged: {}", told[0].1);

    // The row is gone from the wait, so the passes that keep reading the same records say nothing.
    run(&q, 2);
    assert_eq!(
        w.door.told.lock().unwrap().len(),
        1,
        "a verdict already taken is not woken twice"
    );
}

/// A re-gate is asked for BY a session, and only that session is woken - the daemon's other
/// sessions waited on nothing.
#[test]
fn a_regate_wakes_the_session_that_asked_for_it_and_no_other() {
    let w = World::new("wake-regate");
    *w.door.live.lock().unwrap() = vec!["s-a".to_string(), "s-b".to_string()];
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-a", &|_| {})
        .expect("re-gated");

    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);

    let told = w.door.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "only the asker: {told:?}");
    assert_eq!(told[0].0, "s-a");
    assert!(
        told[0]
            .1
            .starts_with("[queue] the gate of target `main` at "),
        "{}",
        told[0].1
    );
    assert!(told[0].1.contains(" is green: "), "{}", told[0].1);
}

/// A session that is gone is skipped: the wake is not a message in a queue nobody drains, and the
/// verdict is still the row a person reads in the pane.
#[test]
fn a_waiting_session_that_is_gone_is_skipped() {
    let w = World::new("wake-gone");
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-gone", &|_| {})
        .expect("re-gated");

    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 3);

    assert!(
        w.door.told.lock().unwrap().is_empty(),
        "a closed session is skipped, not woken"
    );
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.state, HealthState::Green, "the pane still shows it");
}

/// A verdict is woken once PER VERDICT: a column that fails, is restarted, and fails again is two
/// rows - the restart is what asks for the second.
#[test]
fn a_restart_asks_again_so_the_next_verdict_wakes_again() {
    let w = World::new("wake-restart");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    let _ = (base, head);
    // The branch's own work breaks the target's gate, so the landing's verdict is `failed`.
    commit(&wt, "broken", "x\n", "break it");
    let row = crate::mergequeue::enqueue::enqueue_branch(
        &w.store(),
        &w.repo,
        "agent/one",
        None,
        "wire the thing",
        "s-one",
        false,
        gate::now_ms(),
    )
    .expect("queued");
    *w.door.live.lock().unwrap() = vec!["s-one".to_string()];

    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let m = w.accept(&row.id, "test/a");
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Failed
    );
    assert_eq!(w.door.told.lock().unwrap().len(), 1, "the first verdict");

    crate::mergequeue::verbs::restart(&w.store(), &m, "s-one", &|_| {}).expect("restarted");
    run(&q, 2);
    let told = w.door.told.lock().unwrap().clone();
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Failed,
        "the same gate, the same verdict"
    );
    assert_eq!(
        told.len(),
        2,
        "a restart asks again, so the same verdict wakes again: {told:?}"
    );
    assert!(told[1].1.contains(" is failed: "), "{}", told[1].1);
}

// ===== Two tiers: a quick gate before the landing, a full one after =====

/// A gate that runs the real steps and remembers what each run was asked for, in order - the only
/// way a test can say *the full gate ran once* and not once per landing.
#[derive(Clone, Default)]
struct Recording(Arc<Mutex<Vec<Vec<String>>>>);

impl Recording {
    fn runs(&self) -> Vec<Vec<String>> {
        self.0.lock().unwrap().clone()
    }
    /// How many runs asked for `step` - which tells the full gate's own runs from a bisection's,
    /// which asks for the one step that failed.
    fn of(&self, step: &str) -> usize {
        self.runs()
            .iter()
            .filter(|r| r.iter().any(|s| s == step))
            .count()
    }
}

impl GateRunner for Recording {
    fn run(&self, wt: &Path, steps: &[String], ctl: &GateControl) -> GateRun {
        self.0.lock().unwrap().push(steps.to_vec());
        LocalGate.run(wt, steps, ctl)
    }
    fn run_for(
        &self,
        wt: &Path,
        steps: &[String],
        ctl: &GateControl,
        subject: &crate::mergequeue::gate::GateSubject,
    ) -> GateRun {
        self.0.lock().unwrap().push(steps.to_vec());
        LocalGate.run_for(wt, steps, ctl, subject)
    }
    fn name(&self) -> String {
        "local".into()
    }
}

/// A `pass` loop that drives a row's OWN gate to its verdict without settling - a settle drives
/// every gate the verdict starts, and a test that wants to look at what a landing leaves before the
/// full gate takes the next pass must not let it.
///
/// Bounded by [`SERVE_BUDGET`], as [`pass_until`] is: the gate is a real process, and a count of
/// passes is a guess at how fast a loaded box runs one.
fn drive(w: &World, q: &RepoQueue, id: &str) -> MergeState {
    let stop = AtomicBool::new(false);
    let state = || w.store().merge_row(id).unwrap().unwrap().state;
    let left = crate::testing::wait_until(SERVE_BUDGET, || {
        if !matches!(state(), MergeState::Queued | MergeState::Gating) {
            return true;
        }
        let _ = q.pass(&stop).unwrap();
        false
    });
    let state = state();
    assert!(left, "`{id}` never left the queue: {state:?}");
    state
}

/// A project that declares one `Merge gate` section is the project it was: that gate lands the
/// branch AND is the target's health, with no second run on the landed tip.
#[test]
fn one_gate_section_is_the_landing_and_the_targets_health() {
    let w = World::new("one-tier");
    let gate = Arc::new(Recording::default());
    let q = w.auto_worker(gate.clone(), "a");
    // The queue judges a tip nobody has judged yet - that is the one run before any landing.
    run(&q, 1);
    assert_eq!(gate.of("test ! -f broken"), 1, "the pristine tip");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    run(&q, 1);
    let m = w.accept("one", "test/a");
    assert_eq!(drive(&w, &q, &m), MergeState::Landed);
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.sha, w.tip());
    assert!(
        full_owed_base(&health.evidence).is_none(),
        "one section means nothing is owed: {}",
        health.evidence
    );
    run(&q, 2);
    assert_eq!(
        gate.of("test ! -f broken"),
        2,
        "one run for the pristine tip and one for the branch - nothing runs on the landed tip: \
         {:?}",
        gate.runs()
    );
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.state, HealthState::Green);
    assert_eq!(health.sha, w.tip());
    assert!(
        full_owed_base(&health.evidence).is_none(),
        "{}",
        health.evidence
    );
}

/// Two sections: the quick gate decides the landing, and the full gate judges the tip afterwards.
/// The landing is green while the full gate has not run, and main's row says the full gate is owed.
#[test]
fn a_quick_gate_lands_and_the_full_gate_judges_the_tip_afterwards() {
    let w = World::with_agents("two-tier", TWO_TIER_MD);
    let gate = Arc::new(Recording::default());
    let q = w.auto_worker(gate.clone(), "a");
    run(&q, 1);
    // The pristine tip is the one full run before the landing.
    let before = gate.of("test ! -f full-broken");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    run(&q, 1);
    let m = w.accept("one", "test/a");
    assert_eq!(drive(&w, &q, &m), MergeState::Landed);
    let landed = w.store().merge_row(&m).unwrap().unwrap();
    assert!(
        landed
            .gate_steps
            .iter()
            .any(|s| s.command == "test ! -f quick-broken"),
        "the landing ran the QUICK tier: {:?}",
        landed.gate_steps
    );
    assert!(
        !landed
            .gate_steps
            .iter()
            .any(|s| s.command == "test ! -f full-broken"),
        "and not the full one: {:?}",
        landed.gate_steps
    );
    // Nothing left to land, so the full gate runs on the landed tip - once.
    run(&q, 2);
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.state, HealthState::Green, "{health:?}");
    assert_eq!(health.sha, w.tip());
    assert!(
        full_owed_base(&health.evidence).is_none(),
        "judged, so nothing is owed: {}",
        health.evidence
    );
    assert_eq!(
        gate.of("test ! -f full-broken"),
        before + 1,
        "one full run for the landing: {:?}",
        gate.runs()
    );
}

/// One full run covers every landing since the last tip it judged: two branches land on the quick
/// gate, and the full gate runs ONCE over the pair rather than once per landing.
#[test]
fn the_full_gate_covers_two_landings_in_one_run() {
    let w = World::with_agents("two-tier-batch", TWO_TIER_MD);
    let gate = Arc::new(Recording::default());
    let q = w.worker(gate.clone(), "a");
    run(&q, 1);
    let (wt1, base, head1) = branch(&w.repo, "one", "one.txt");
    let (wt2, _, head2) = branch(&w.repo, "two", "two.txt");
    w.enqueue("one", &wt1, &base, &head1);
    w.enqueue("two", &wt2, &base, &head2);
    run(&q, 1);
    let m1 = w.accept("one", "test/a");
    let m2 = w.accept("two", "test/a");
    let before = gate.of("test ! -f full-broken");
    // The first lands; the second is still in line, so the full gate WAITS for it - and the row it
    // leaves says so.
    assert_eq!(drive(&w, &q, &m1), MergeState::Landed);
    assert_eq!(
        gate.of("test ! -f full-broken"),
        before,
        "no full run while a branch is still in line: {:?}",
        gate.runs()
    );
    let owed = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(
        owed.state,
        HealthState::Green,
        "nothing about the tip halts"
    );
    assert_eq!(
        full_owed_base(&owed.evidence),
        w.store().merge_row(&m1).unwrap().unwrap().onto_sha.clone(),
        "the batch starts at the tip the first landing went onto: {}",
        owed.evidence
    );
    assert_eq!(drive(&w, &q, &m2), MergeState::Landed);
    // Both are down the quick gate, so nothing is in line and the full gate runs once over the tip
    // both landings made.
    run(&q, 2);
    assert_eq!(
        w.store().merge_row(&m1).unwrap().unwrap().state,
        MergeState::Landed
    );
    assert_eq!(
        w.store().merge_row(&m2).unwrap().unwrap().state,
        MergeState::Landed
    );
    assert_eq!(
        gate.of("test ! -f full-broken"),
        before + 1,
        "one run for two landings: {:?}",
        gate.runs()
    );
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.sha, w.tip());
    assert!(
        health.evidence.contains("2 landing(s) since"),
        "the row says what the batch was: {}",
        health.evidence
    );
}

/// A red full gate on a batch of two: the failing step is re-run at the midpoint, the second
/// landing is the one that broke main, it is reverted with a commit of its own, and the session
/// that landed it is told - with the failing step and the end of its output.
#[test]
fn a_red_full_gate_bisects_to_the_second_landing_and_reverts_it() {
    let w = World::with_agents("two-tier-red", TWO_TIER_MD);
    *w.door.live.lock().unwrap() = vec!["s-two".to_string()];
    let gate = Arc::new(Recording::default());
    let q = w.worker(gate.clone(), "a");
    run(&q, 1);
    // The first landing is a plain file; the second adds the one the full gate refuses.
    let (wt1, base, head1) = branch(&w.repo, "one", "one.txt");
    let (wt2, _, head2) = branch(&w.repo, "two", "full-broken");
    w.enqueue("one", &wt1, &base, &head1);
    w.enqueue("two", &wt2, &base, &head2);
    run(&q, 1);
    let m1 = w.accept("one", "test/a");
    let m2 = w.accept("two", "test/a");
    assert_eq!(drive(&w, &q, &m1), MergeState::Landed);
    assert_eq!(drive(&w, &q, &m2), MergeState::Landed);
    let red = w.tip();
    assert_eq!(
        w.store()
            .merge_row(&m2)
            .unwrap()
            .unwrap()
            .landed_sha
            .as_deref(),
        Some(red.as_str()),
        "the second landing is the tip"
    );
    // And now the full gate: red, bisected, reverted, and the reverted tip gated again (green).
    run(&q, 6);
    let after = w.tip();
    assert_ne!(after, red, "main moved: the landing was reverted");
    let subject = git::subject_of(&w.repo, &after).unwrap_or_default();
    assert!(
        subject.starts_with("revert: work on two - full gate red at"),
        "the revert names the landing and the tip that was red: {subject}"
    );
    assert!(
        !w.repo.join("full-broken").exists(),
        "the file the full gate choked on is gone from main"
    );
    assert_eq!(
        sh(&w.repo, &["rev-parse", "main~1"]),
        red,
        "the revert sits on top of the tip that was red"
    );
    // The row: the landing that was reverted is `failed`, and says what took it back.
    let reverted = w.store().merge_row(&m2).unwrap().unwrap();
    assert_eq!(reverted.state, MergeState::Failed, "{reverted:?}");
    assert!(
        reverted.evidence.contains("reverted on `main`"),
        "{}",
        reverted.evidence
    );
    // The session that landed it was woken, through the door a gate's verdict uses.
    let told = w.door.told.lock().unwrap().clone();
    assert!(
        told.iter()
            .any(|(s, t)| s == "s-two" && t.contains("was REVERTED") && t.contains("full-broken")),
        "the lander is told, with the failing step: {told:?}"
    );
    // The first landing is still on main and was never reverted.
    assert_eq!(
        w.store().merge_row(&m1).unwrap().unwrap().state,
        MergeState::Landed
    );
    // Main is green again: the full gate ran on the reverted tip.
    let health = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(health.state, HealthState::Green, "{health:?}");
    assert_eq!(health.sha, after);
    assert!(
        full_owed_base(&health.evidence).is_none(),
        "the reverted tip was judged: {}",
        health.evidence
    );
    assert!(gate.of("test ! -f full-broken") >= 2, "{:?}", gate.runs());
}

/// A commit nobody's queue landed is not a landing to take back: main is parked on a person instead,
/// and nothing is reverted.
#[test]
fn a_commit_no_landing_made_parks_main_with_no_revert() {
    let w = World::with_agents("two-tier-hand", TWO_TIER_MD);
    let q = w.auto_worker(Arc::new(Recording::default()), "a");
    run(&q, 1);
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    run(&q, 1);
    let m = w.accept("one", "test/a");
    // The landing alone: it is green for both tiers.
    run(&q, 4);
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Landed
    );
    // A person commits the file that breaks the full gate straight onto main.
    let hand = commit(&w.repo, "full-broken", "x\n", "by hand");
    let health = {
        run(&q, 3);
        w.store().target_health(&w.key(), "main").unwrap().unwrap()
    };
    assert_eq!(health.state, HealthState::Red, "{health:?}");
    assert!(
        health.evidence.contains("a person has to act"),
        "{}",
        health.evidence
    );
    assert_eq!(
        w.tip(),
        hand,
        "nothing was reverted: the commit that broke it is not a landing"
    );
    assert_eq!(
        w.store().merge_row(&m).unwrap().unwrap().state,
        MergeState::Landed,
        "and the landing is untouched"
    );
}

/// A person's `/queue rm` of a review row is no verdict, so the gate's wake never says it: the
/// row's owner is told once, and a live owner is the only one told.
#[test]
fn a_removed_review_row_tells_its_live_owner_once() {
    let w = World::new("rm-tells-owner");
    let (wt, base, head) = branch(&w.repo, "told", "told.txt");
    w.enqueue("told", &wt, &base, &head);
    *w.door.live.lock().unwrap() = vec!["s-told".into(), "s-main".into(), "s-mover".into()];
    *w.door.roots.lock().unwrap() = vec!["s-main".into()];
    let said =
        crate::mergequeue::verbs::remove_told(&w.store(), "told", "s-mover", &|_| {}, &*w.door)
            .expect("a waiting review row can be removed");
    assert!(said.contains("told `s-told`"), "{said}");
    let told = w.door.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:#?}");
    assert_eq!(told[0].0, "s-told");
    assert!(
        told[0].1.contains("withdrawn by the operator"),
        "{}",
        told[0].1
    );
    // Once: the row is withdrawn now, so a second rm is refused and tells nobody.
    assert!(
        crate::mergequeue::verbs::remove_told(&w.store(), "told", "s-mover", &|_| {}, &*w.door)
            .is_err()
    );
    assert_eq!(w.door.told.lock().unwrap().len(), 1);
}

// ===== The target gate is opt-in by default =====

/// Opening a daemon on an assigned repository with a free queue lease starts NO target gate when
/// the project did not opt in and nothing is enqueued.
#[test]
fn a_daemon_that_opens_with_no_enqueued_work_gates_no_target_by_default() {
    let w = World::new("no-auto-gate");
    let gate = Arc::new(Recording::default());
    // A daemon serves only repositories `[queue] serve` assigns; `serve = ["."]` assigns
    // this fixture's repository so the daemon takes its lease and the opt-out is what is measured.
    let e = env_with(
        gate.clone(),
        w.door.clone(),
        "open",
        QueueSettings {
            serve: vec![PathBuf::from(".")],
            ..Default::default()
        },
    );
    let service = QueueService {
        store_path: w.db.clone(),
        workspace: w.repo.clone(),
        env: e,
        not_target_said: Default::default(),
        holder_said: Default::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let h = std::thread::spawn({
        let stop = stop.clone();
        move || service.run(&stop)
    });
    let saw_lease = crate::testing::wait_until(Duration::from_secs(10), || {
        !w.store().queue_leases().unwrap().is_empty()
    });
    std::thread::sleep(Duration::from_millis(500));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    h.join().unwrap();
    assert!(saw_lease, "the daemon took the lease");
    assert!(
        w.store().target_health(&w.key(), "main").unwrap().is_none(),
        "a daemon opening with no work must not gate the target"
    );
    assert!(
        gate.runs().is_empty(),
        "no target gate ran on open: {:?}",
        gate.runs()
    );
}

/// Taking the queue does not re-gate a judged tip unless the project opted in.
#[test]
fn taking_the_queue_does_not_regate_without_the_opt_in() {
    let w = World::new("no-regate-start");
    w.store()
        .set_target_health(
            &TargetHealth {
                repository: w.key(),
                target: "main".into(),
                sha: w.tip(),
                state: HealthState::Red,
                checked_ms: gate::now_ms(),
                evidence: "red".into(),
                gate_steps: vec![],
            },
            "test",
        )
        .unwrap();
    let off = at_start(&w, &QueueSettings::default(), gate::now_ms());
    assert!(off.regated.is_empty(), "default off: {off:?}");
    assert_eq!(
        w.store()
            .target_health(&w.key(), "main")
            .unwrap()
            .unwrap()
            .state,
        HealthState::Red
    );
    let on = at_start(
        &w,
        &QueueSettings {
            auto_gate: true,
            ..QueueSettings::default()
        },
        gate::now_ms(),
    );
    assert_eq!(on.regated, vec!["main".to_string()], "opt-in still regates");
}

/// An explicitly enqueued branch still makes its target the queue's business with auto-gate off.
#[test]
fn an_enqueued_branch_still_gates_the_target_with_auto_gate_off() {
    let w = World::new("enqueue-gates");
    commit(&w.repo, "broken", "x\n", "a tip that breaks the gate");
    let (wt, base, head) = branch(&w.repo, "one", "one.txt");
    w.enqueue("one", &wt, &base, &head);
    let q = w.worker(Arc::new(LocalGate), "a");
    run(&q, 1);
    let h = w
        .store()
        .target_health(&w.key(), "main")
        .unwrap()
        .expect("the enqueued branch gated its target");
    assert_eq!(h.state, HealthState::Red, "{h:?}");
}

/// An explicit `/queue regate` still gates the target with auto-gate off.
#[test]
fn an_explicit_regate_runs_with_auto_gate_off() {
    let w = World::new("regates-explicitly");
    let q = w.worker(Arc::new(LocalGate), "a");
    crate::mergequeue::verbs::regate(&w.store(), &w.key(), "main", "operator:s-1", &|_| {})
        .unwrap();
    run(&q, 1);
    let h = w.store().target_health(&w.key(), "main").unwrap().unwrap();
    assert_eq!(h.state, HealthState::Green, "{h:?}");
    assert_eq!(h.sha, w.tip());
}

/// The owner that put the row up is gone: the project's live main session is told instead, and
/// the mover is not told what they just did.
#[test]
fn a_removed_review_row_whose_owner_is_gone_tells_the_project() {
    let w = World::new("rm-owner-gone");
    let (wt, base, head) = branch(&w.repo, "gone", "gone.txt");
    w.enqueue("gone", &wt, &base, &head);
    *w.door.live.lock().unwrap() = vec!["s-main".into(), "s-mover".into()];
    *w.door.roots.lock().unwrap() = vec!["s-main".into(), "s-mover".into()];
    let said =
        crate::mergequeue::verbs::remove_told(&w.store(), "gone", "s-mover", &|_| {}, &*w.door)
            .expect("a waiting review row can be removed");
    let told = w.door.told.lock().unwrap().clone();
    assert_eq!(
        told.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(),
        vec!["s-main"],
        "{said}"
    );
}
