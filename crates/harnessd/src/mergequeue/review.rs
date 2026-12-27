//! The review queue's reviewers - the half that runs on the queue's own SESSION: a reviewer
//! is a `task` child of the gatekeeper session.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use letibot_sessionlog::SessionEvent;
use letibot_tokencore::store::{
    Approval, MergePriority, Move, NewReview, ReviewKind, ReviewRow, ReviewState, Store, StoreError,
};
use letibot_tools::builtins::task::{
    TaskRunner, TaskSpec, TaskStatus, WorktreePlacement, WorktreeSpec,
};
use letibot_tools::builtins::verdict::ReviewDesk;
use letibot_tools::gatekeeper::{
    Decision, Door, ReviewRequest, TestChanges, test_change_names, test_gate,
};
use letibot_tools::testchange;

use super::capacity;
use super::gate::now_ms;
use super::git;
use super::model_limit;
use super::notices;
use super::serve::MAX_REVIEW_ATTEMPTS;
use super::settings::{QueueSettings, RedTarget};
use crate::sessions::gatekeeper::ReviewerPlacement;

pub mod claude;
pub mod hosts;

use hosts::ReviewHosts;

/// What the reviewers' host needs to serve its claimed rows.
pub struct Pool<'a> {
    pub store: &'a Store,
    pub runner: &'a dyn TaskRunner,
    pub desk: &'a ReviewDesk,
    /// The session the reviewers are children of.
    pub host: &'a str,
    /// This daemon's lease identity - the owner the queue's thread claimed the rows as.
    pub me: &'a str,
    pub placement: ReviewerPlacement,
    pub events: &'a dyn Fn(SessionEvent),
    /// A repository's alert, published only where that repository's sessions are
    /// ([`super::publish_for_repository`] in the daemon) - never on every hub.
    pub warn: &'a dyn Fn(&str, SessionEvent),
    /// Send a refusal's complaints to a session (`TaskRunner::send`).
    pub deliver: &'a dyn Fn(&str, &str) -> Result<String, String>,
    /// The queue's door, when this pool is served by one that has sessions: a refusal on a branch a
    /// package owns is routed to that package (reopened when it has ended) and bounded per branch
    /// (`mergequeue::package`). `None` is today's refusal for every branch.
    pub door: Option<&'a dyn super::serve::QueueDoor>,
    /// Whether a session is live in this daemon now - [`super::serve::QueueDoor::session_live`]'s
    /// answer, asked when a refusal has nobody in its own tree to go to and a live session of the
    /// same workspace is looked for ([`live_session_in_workspace`]); nothing else here asks it.
    pub live: &'a dyn Fn(&str) -> bool,
    pub settings: &'a dyn Fn(&Path) -> Result<QueueSettings, String>,
    /// Where a VM reviewer's fresh clone is made.
    pub clones: PathBuf,
    /// The skills every reviewer is started with, from `[queue] reviewer_skills` for the repository
    /// being served. Empty is the ordinary case.
    pub reviewer_skills: &'a [String],
    /// This daemon's one pool of machines, shared with the queue's workers so the per-host cap
    /// counts every reviewer it runs.
    pub machines: Arc<ReviewHosts>,
    /// The machines `machines` may use, from [`crate::config::Config::reviewer_hosts`]: `None` is
    /// every declared host, a list is exactly those. One per daemon, not per repository.
    pub reviewer_hosts: Option<Vec<String>>,
    /// What holds each busy VM slot, one line per tap (`crate::vm_reap::slot_holders`), read when a
    /// capacity wait is raised as long, so the notice says what to free instead of only that all are
    /// busy.
    pub slots: &'a dyn Fn() -> Vec<String>,
    /// This daemon's Claude Code reviewers (`claude -p`), when a project may run any: `None` is a
    /// daemon (or a test) that starts only letibot children, and a project that asked for a Claude
    /// reviewer on one is refused by name rather than quietly given the other kind.
    pub claude: Option<&'a claude::Runs>,
    /// The queue session's `review_` layers, when the daemon has opened them: the words a reviewer
    /// is started with and the rung its verdict must reach. `None` is a queue served with nothing in
    /// force.
    pub layers: Option<&'a dyn ReviewLayers>,
}

/// The queue's `review_` hooks, as the queue's own stack answers them. A trait because the pool is
/// built by the session's thread and asked from its passes, and a test's queue is neither.
pub trait ReviewLayers: Send + Sync {
    /// The layer's words for one reviewer's brief, or `None` when nothing answers.
    fn brief(&self, req: &ReviewRequest) -> Option<letibot_plugin::review::Brief>;

    /// The rung a layer requires of a verdict - never a way to reach one.
    fn floor(&self, decision: Decision) -> Option<letibot_plugin::review::Floor>;
}

/// [`ReviewLayers`] over the review queue session's live plugin host: the daemon's one impl.
pub struct Layers {
    host: Arc<crate::plugins::PluginHost>,
    hub: Arc<letibot_sessionlog::hub::Hub>,
}

impl Layers {
    pub fn new(
        host: Arc<crate::plugins::PluginHost>,
        hub: Arc<letibot_sessionlog::hub::Hub>,
    ) -> Layers {
        Layers { host, hub }
    }
}

impl ReviewLayers for Layers {
    fn brief(&self, req: &ReviewRequest) -> Option<letibot_plugin::review::Brief> {
        self.host.review_brief(&self.hub, req)
    }

    fn floor(&self, decision: Decision) -> Option<letibot_plugin::review::Floor> {
        self.host.review_floor(&self.hub, decision)
    }
}

/// What one pass of [`serve`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Served {
    pub started: usize,
    pub moved: bool,
    /// Refusals nobody heard that this pass handed to a session which had opened since - see
    /// [`redeliver_refusals`].
    pub redelivered: usize,
}

impl Pool<'_> {
    fn announce(&self, queue: &str, id: &str, to: &str, why: &str) {
        (self.events)(SessionEvent::QueueMoved {
            queue: queue.into(),
            id: id.into(),
            to: to.into(),
            why: why.into(),
        });
    }

    pub(super) fn raise(&self, repository: &str, code: &str, detail: String) {
        eprintln!("  review queue: {code}: {detail}");
        (self.warn)(repository, SessionEvent::warning(code, detail));
    }

    fn mv(&self, r: &ReviewRow, to: ReviewState, mv: Move) -> Result<bool, StoreError> {
        let why = mv.why.clone();
        let ok = self.store.move_review(&r.id, r.state, to, &mv, now_ms())?;
        if ok {
            self.announce("review", &r.id, to.as_str(), &why);
        }
        Ok(ok)
    }

    /// End a reviewer the row no longer wants: a session's child is killed by its runner, a Claude
    /// run is ended with `SIGINT` - the two acts each kind of reviewer understands.
    fn stop(&self, child: &str, now_ms: u64) {
        match self.claude.filter(|runs| runs.owns(child)) {
            Some(runs) => runs.stop(child, now_ms),
            None => {
                let _ = self.runner.kill(child);
            }
        }
    }

    /// Write onto the review's own row what its Claude run left behind: the conversation a re-review
    /// resumes (`None` keeps the one already stored) and no run in flight.
    fn keep_the_conversation(
        &self,
        r: &ReviewRow,
        session: Option<&str>,
    ) -> Result<(), StoreError> {
        self.store
            .put_claude_review(&r.id, &r.repository, &r.branch, session, None, now_ms())
    }

    /// An attempt that reached no verdict: back to `waiting`, counted; the third is a raise. A
    /// quota-class provider loss judged nothing and never counts toward that block.
    fn attempt_failed(&self, r: &ReviewRow, why: String) -> Result<bool, StoreError> {
        if model_limit::is_quota_class_loss(&why) {
            return self.wait_for_quota(r, &why);
        }
        let attempts = r.attempts + 1;
        let base = Move::new(self.me, why.clone())
            .owned_by(self.me)
            .set("owner", "")
            .clear("reviewer")
            .clear("deadline_ms")
            .set("attempts", attempts)
            .set("failure", why.clone());
        if attempts >= MAX_REVIEW_ATTEMPTS {
            let said = self.blocked_sentence(r, attempts, &why);
            let ok = self.mv(r, ReviewState::Blocked, base.set("failure", said.clone()))?;
            if ok {
                self.raise(
                    &r.repository,
                    "queue_blocked",
                    notices::blocked_after(r, &said),
                );
            }
            Ok(ok)
        } else {
            self.mv(r, ReviewState::Waiting, base)
        }
    }

    /// Why a review is blocked, in one sentence a person can act on - every counted attempt at
    /// this head, by its own gist (firecode's `error:` line, not its banner), oldest first
    fn blocked_sentence(&self, r: &ReviewRow, attempts: u32, last: &str) -> String {
        let history = self.store.transitions("review", &r.id).unwrap_or_default();
        // The counted failures are the moves from `reviewing` back to `waiting` that were not a
        // wait of their own (a capacity wait, a tree that could not be made), since the count was
        // last reset (a restart, a new head: a move INTO `waiting` from anywhere but `reviewing`).
        let mut earlier: Vec<String> = Vec::new();
        for t in history.iter().rev() {
            let from = t.from_state.as_deref().unwrap_or("");
            if t.to_state == "waiting" && from == "reviewing" {
                if !t.why.starts_with(capacity::WAITING_FOR_SLOT)
                    && !t.why.starts_with(WAITING_FOR_TREE)
                    && !model_limit::is_a_limit_clause(&t.why)
                    && !model_limit::is_quota_clause(&t.why)
                {
                    earlier.push(t.why.clone());
                }
            } else if (t.to_state == "waiting" && from != "waiting") || t.from_state.is_none() {
                break;
            }
        }
        earlier.reverse();
        let keep = (attempts as usize).saturating_sub(1);
        let skip = earlier.len().saturating_sub(keep);
        let mut all: Vec<String> = earlier.into_iter().skip(skip).collect();
        all.push(last.to_string());
        let placement = all
            .iter()
            .all(|w| w.contains("placing this session in a firecode VM"));
        let gists: Vec<String> = all.iter().map(|w| capacity::gist(w)).collect();
        notices::attempts_spent(attempts, &r.head_sha, &gists, placement)
    }

    /// firecode had no free slot for the reviewer - not an attempt, and not a block: the row goes
    /// back to `waiting` with a not-before time ([`capacity::retry_after_ms`]), says so once in the
    /// routine register, and raises once when the wait is long. See [`capacity`].
    fn wait_for_slot(&self, r: &ReviewRow, cap: &capacity::VmCapacity) -> Result<bool, StoreError> {
        let history = self.store.transitions("review", &r.id)?;
        let streak = capacity::streak(&history);
        // The wait is the branch's, not the row's. A red branch gets a new row per red tip
        // (`red-<branch>-<sha>`), and each row's own streak raised its own two notices for one
        // wait that never ended.
        let others = self.branch_streaks(r)?;
        let wait = capacity::branch_wait(streak, &others);
        let nth = streak.refusals + 1;
        let now = now_ms();
        let since = wait.since_ms.unwrap_or(now);
        let waited = now.saturating_sub(since);
        let delay = capacity::retry_after_ms(nth);
        let long = waited >= capacity::LONG_WAIT_MS && !wait.raised;
        let why = notices::capacity_wait(
            r,
            &cap.busy_line(),
            delay / 60_000,
            nth,
            long.then_some(waited / 60_000),
        );
        let ok = self.mv(
            r,
            ReviewState::Waiting,
            Move::new(self.me, why.clone())
                .owned_by(self.me)
                .set("owner", "")
                .clear("reviewer")
                .set("deadline_ms", now + delay)
                .set("failure", why),
        )?;
        if !ok {
            return Ok(false);
        }
        if wait.first {
            self.raise(
                &r.repository,
                "queue_waiting_for_vm",
                notices::waiting_for_vm(r, &cap.busy_line()),
            );
        }
        if long {
            self.raise(
                &r.repository,
                "queue_vm_slots_exhausted",
                notices::vm_slots_exhausted(
                    r,
                    waited / 60_000,
                    &cap.busy_line(),
                    &cap.raise_ceiling,
                    &(self.slots)(),
                ),
            );
        }
        Ok(true)
    }

    /// Every machine the placement may use is full. A wait with a short not-before time, never an
    /// attempt and never a block.
    fn wait_for_room(&self, r: &ReviewRow, why: String) -> Result<bool, StoreError> {
        let failure = format!("{}{why}", capacity::WAITING_FOR_ROOM);
        self.mv(
            r,
            ReviewState::Waiting,
            Move::new(self.me, failure.clone())
                .owned_by(self.me)
                .set("owner", "")
                .clear("reviewer")
                .set("deadline_ms", now_ms() + capacity::ROOM_RETRY_MS)
                .set("failure", failure),
        )
    }

    /// A reviewer whose machine refused it runs here instead, with no attempt spent. The new child
    /// goes on `still`: the pass prunes the desk and pool against that list, so a child opened after
    /// it was taken would be closed in the pass that opened it.
    fn retry_locally(
        &self,
        r: &ReviewRow,
        host: &str,
        why: &str,
        still: &mut Vec<String>,
    ) -> Result<bool, StoreError> {
        match start_reviewer(self, r, true) {
            Ok(Started {
                handle,
                req,
                machine,
            }) => {
                let said = format!(
                    "the reviewer on {host} could not be placed - {} - so this one runs here \
                     ({handle})",
                    capacity::gist(why)
                );
                let moved = self.mv(
                    r,
                    ReviewState::Reviewing,
                    Move::new(self.me, said)
                        .owned_by(self.me)
                        .set("reviewer", handle.clone()),
                )?;
                if moved {
                    if let Some(m) = &machine {
                        self.machines.started(&handle, m);
                    }
                    self.desk.opened(self.host, &handle, &r.id, req);
                    still.push(handle);
                } else {
                    let _ = self.runner.kill(&handle);
                }
                Ok(moved)
            }
            Err(CouldNotStart::Full(why)) => self.wait_for_room(r, why),
            Err(CouldNotStart::Tree(why)) => self.wait_for_tree(r, why),
            Err(CouldNotStart::Runner(local)) => {
                let said = format!(
                    "the reviewer could not be placed on {host} - {} - and could not start here \
                     either: {local}",
                    capacity::gist(why)
                );
                self.attempt_failed(r, said)
            }
        }
    }

    /// The reviewer's model refused with a limit that has a reset: not an attempt, and not a block -
    /// the branch was never judged, and the clock that lifts it is the provider's. The row waits to
    /// the reset, keeps naming the child, and is re-asked at the reset or when the door has room.
    fn wait_for_limit(
        &self,
        r: &ReviewRow,
        limit: &model_limit::ModelLimit,
    ) -> Result<bool, StoreError> {
        let now = now_ms();
        let reset = crate::harness::limit::clock_words_from(now, limit.reset_ms);
        let said = notices::limit_wait(r, &limit.model, &reset);
        let ok = self.mv(
            r,
            ReviewState::Waiting,
            Move::new(self.me, said.clone())
                .owned_by(self.me)
                .set("owner", "")
                .set("failure", said)
                .set("deadline_ms", limit.reset_ms),
        )?;
        if ok {
            self.raise(
                &r.repository,
                "queue_reviewer_limited",
                notices::reviewer_limited(r, &limit.model, &reset),
            );
        }
        Ok(ok)
    }

    /// A quota-class provider loss (spent account, plan expired, transient quota) is not a failed
    /// review attempt: the branch was never judged, and three such losses must not block it.
    fn wait_for_quota(&self, r: &ReviewRow, why: &str) -> Result<bool, StoreError> {
        let now = now_ms();
        let said = notices::quota_wait(r, why);
        self.mv(
            r,
            ReviewState::Waiting,
            Move::new(self.me, said.clone())
                .owned_by(self.me)
                .set("owner", "")
                .clear("reviewer")
                .set("deadline_ms", now + model_limit::QUOTA_RETRY_MS)
                .set("failure", said),
        )
    }

    /// A reviewer whose stored session has no transcript to reopen starts fresh: nothing was
    /// judged and no attempt is spent.
    fn restart_fresh(
        &self,
        r: &ReviewRow,
        child: &str,
        why: &str,
        still: &mut Vec<String>,
    ) -> Result<bool, StoreError> {
        match start_reviewer(self, r, false) {
            Ok(Started {
                handle,
                req,
                machine,
            }) => {
                let said = format!(
                    "reviewer {child} had no stored transcript to reopen ({}) — reviewer {handle} \
                     started fresh on {}; nothing was judged and no attempt is counted",
                    capacity::gist(why),
                    r.head_sha
                );
                let moved = self.mv(
                    r,
                    ReviewState::Reviewing,
                    Move::new(self.me, said)
                        .owned_by(self.me)
                        .set("reviewer", handle.clone()),
                )?;
                if moved {
                    if let Some(m) = &machine {
                        self.machines.started(&handle, m);
                    }
                    self.desk.opened(self.host, &handle, &r.id, req);
                    still.push(handle);
                } else {
                    let _ = self.runner.kill(&handle);
                }
                Ok(moved)
            }
            Err(CouldNotStart::Full(why)) => self.wait_for_room(r, why),
            Err(CouldNotStart::Tree(why)) => self.wait_for_tree(r, why),
            Err(CouldNotStart::Runner(why)) => self.attempt_failed(
                r,
                format!("a reviewer for `{}` could not start: {why}", r.branch),
            ),
        }
    }

    /// The same wait for a reviewer that is a PROCESS: its run named the reset and nothing else, so
    /// the row is held to that instant and no pass asks anything earlier - see
    /// [`model_limit::WAITING_FOR_CLAUDE_LIMIT`] and the lift check in [`super::serve`].
    fn wait_for_claude_limit(&self, r: &ReviewRow, reset_ms: u64) -> Result<bool, StoreError> {
        let now = now_ms();
        let reset = crate::harness::limit::clock_words_from(now, reset_ms);
        let said = notices::claude_limit_wait(r, &reset);
        let ok = self.mv(
            r,
            ReviewState::Waiting,
            Move::new(self.me, said.clone())
                .owned_by(self.me)
                .set("owner", "")
                .set("failure", said)
                .set(
                    "deadline_ms",
                    now + model_limit::bounded_hold(reset_ms, now),
                ),
        )?;
        if ok {
            self.raise(
                &r.repository,
                "queue_reviewer_limited",
                notices::claude_reviewer_limited(r, &reset),
            );
        }
        Ok(ok)
    }

    /// The reviewer's tree could not be MADE - the clone failed, or the finished clone could
    /// not be put at its name. Not an attempt, and not a block
    fn wait_for_tree(&self, r: &ReviewRow, why: String) -> Result<bool, StoreError> {
        let nth = self.tree_waits(r) + 1;
        // The clause leads, because that is what the queue's claim reads (`capacity::held_until`)
        // to hold the row until its not-before time, and what [`Pool::tree_waits`] counts.
        let said = format!(
            "{WAITING_FOR_TREE}: the reviewer's tree could not be made, so the review waits and \
             is tried again — no attempt is spent on it, and nothing about the branch was judged: \
             {why}"
        );
        self.mv(
            r,
            ReviewState::Waiting,
            Move::new(self.me, said.clone())
                .owned_by(self.me)
                .set("owner", "")
                .clear("reviewer")
                .set("deadline_ms", now_ms() + capacity::retry_after_ms(nth))
                .set("failure", said),
        )
    }

    /// How many times in a row this row has waited for a tree - newest back to the last other
    /// outcome, counted the way [`capacity::streak`] counts a slot wait: a claim, a reviewer started
    /// or a note on a waiting row does not end the run of them.
    fn tree_waits(&self, r: &ReviewRow) -> u32 {
        let history = self.store.transitions("review", &r.id).unwrap_or_default();
        let mut n = 0;
        for t in history.iter().rev() {
            let from = t.from_state.as_deref().unwrap_or("");
            if t.to_state == "waiting" && t.why.starts_with(WAITING_FOR_TREE) {
                n += 1;
            } else if (t.to_state == "reviewing" && matches!(from, "waiting" | "reviewing"))
                || (t.to_state == "waiting" && from == "waiting")
            {
                continue;
            } else {
                break;
            }
        }
        n
    }

    /// The capacity streaks of the OTHER rows of `r`'s branch that are still in line (`waiting` or
    /// `reviewing`) - what [`capacity::branch_wait`] reads.
    fn branch_streaks(&self, r: &ReviewRow) -> Result<Vec<capacity::Streak>, StoreError> {
        let mut out = Vec::new();
        for o in self.store.review_rows(None)? {
            if o.id == r.id
                || o.repository != r.repository
                || o.branch != r.branch
                || !matches!(o.state, ReviewState::Waiting | ReviewState::Reviewing)
            {
                continue;
            }
            let s = capacity::streak(&self.store.transitions("review", &o.id)?);
            if s.refusals > 0 {
                out.push(s);
            }
        }
        Ok(out)
    }
}

/// One pass of the reviewers' host - start, collect, kill. See the module docs.
pub fn serve(p: &Pool) -> Result<Served, StoreError> {
    let mut out = Served::default();
    // The trees no row is on any more, before anything is started - see [`sweep_clones`].
    sweep_clones(p);
    // The other end of a refusal nobody heard - before the rows are read, so a session that
    // opened since the verdict is told in the same pass that starts the next reviewer.
    out.redelivered = redeliver_refusals(p)?;
    out.moved |= out.redelivered > 0;
    let rows = p.store.review_rows(None)?;
    p.machines.refresh(p.reviewer_hosts.as_deref());

    // ---- Reopen the reviewer of every row this daemon claimed whose reviewer is on no desk.
    for r in rows
        .iter()
        .filter(|r| r.state == ReviewState::Reviewing && r.owner == p.me)
    {
        let Some(child) = r.reviewer.as_deref() else {
            continue;
        };
        if p.desk.is_open_for(&r.id)
            || p.claude.is_some_and(|runs| runs.owns(child))
            || !matches!(
                p.runner.collect(child, std::time::Duration::ZERO),
                TaskStatus::Unknown
            )
        {
            continue;
        }
        if reseat(p, r, child)?.is_some() {
            out.started += 1;
        }
        out.moved = true;
    }

    // ---- Start a reviewer for every row this daemon claimed and nobody is on.
    for r in rows
        .iter()
        .filter(|r| r.state == ReviewState::Reviewing && r.owner == p.me && r.reviewer.is_none())
    {
        if p.desk.is_open_for(&r.id) {
            continue;
        }
        match start_reviewer(p, r, false) {
            Ok(started) => {
                let Started {
                    handle,
                    req,
                    machine,
                } = started;
                if p.mv(
                    r,
                    ReviewState::Reviewing,
                    Move::new(p.me, format!("reviewer {handle} started on {}", r.head_sha))
                        .owned_by(p.me)
                        .set("reviewer", handle.clone()),
                )? {
                    if let Some(m) = &machine {
                        p.machines.started(&handle, m);
                    }
                    p.desk.opened(p.host, &handle, &r.id, req);
                    out.started += 1;
                } else {
                    // The row moved under us (a deadline, a person): this reviewer is nobody's.
                    let _ = p.runner.kill(&handle);
                }
                out.moved = true;
            }
            // A tree that could not be made is a WAIT, not an attempt: a clone that failed on a busy
            // disk, on a filesystem, or on another daemon's clone of the same row says nothing about
            // the branch. See [`Pool::wait_for_tree`].
            Err(CouldNotStart::Tree(why)) => {
                p.wait_for_tree(r, why)?;
                out.moved = true;
            }
            Err(CouldNotStart::Full(why)) => {
                // The pool is full, which is a wait - the row goes back in line with a
                // not-before time and nothing counted against it.
                p.wait_for_room(r, why)?;
                out.moved = true;
            }
            Err(CouldNotStart::Runner(why)) if capacity::vm_capacity(&why).is_some() => {
                let cap = capacity::vm_capacity(&why).unwrap_or_default();
                p.wait_for_slot(r, &cap)?;
                out.moved = true;
            }
            Err(CouldNotStart::Runner(why)) => {
                // A reviewer that cannot start RAISES.
                let why = format!("a reviewer for `{}` could not start: {why}", r.branch);
                if p.mv(
                    r,
                    ReviewState::Blocked,
                    Move::new(p.me, why.clone())
                        .owned_by(p.me)
                        .set("owner", "")
                        .set("failure", why.clone())
                        .set("attempts", r.attempts + 1),
                )? {
                    p.raise(
                        &r.repository,
                        "queue_blocked",
                        notices::reviewer_could_not_start(r, &why),
                    );
                }
                out.moved = true;
            }
        }
    }

    // ---- Stop a fixer whose red tip the target has moved past (`RepoQueue` withdraws the fix
    // branch it opened): the same rule a reviewer follows - a child working for a row nobody
    // will act on is stopped, not waited out.
    for r in rows
        .iter()
        .filter(|r| r.kind == ReviewKind::Target && !r.state.is_open())
    {
        let Some(fixer) = r.fixes.as_deref() else {
            continue;
        };
        let Some(tip) = git::branch_head(Path::new(&r.repository), &r.target) else {
            continue;
        };
        if tip == r.head_sha {
            // Still the red tip it was opened for: the fixer has something to fix.
            continue;
        }
        if matches!(
            p.runner.collect(fixer, std::time::Duration::ZERO),
            TaskStatus::Running { .. }
        ) {
            let _ = p.runner.kill(fixer);
            out.moved = true;
        }
    }

    // ---- A fixer whose turn ended with no fix branch up for review: the end goes on the red
    // tip's row, once, so the rows behind it are told it gave up instead of waiting on it.
    for r in rows
        .iter()
        .filter(|r| r.kind == ReviewKind::Target && !r.state.is_open() && r.failure.is_empty())
    {
        let Some(fixer) = r.fixes.as_deref() else {
            continue;
        };
        if git::branch_head(Path::new(&r.repository), &r.target).as_deref()
            != Some(r.head_sha.as_str())
        {
            continue;
        }
        let up = rows.iter().any(|b| {
            b.kind == ReviewKind::Branch && b.fixes.as_deref() == Some(r.head_sha.as_str())
        });
        if up {
            continue;
        }
        let ended = match p.runner.collect(fixer, std::time::Duration::ZERO) {
            TaskStatus::Running { .. } => continue,
            TaskStatus::Done { answer, .. } => format!("its turn ended: {}", first_line(&answer)),
            TaskStatus::Failed { why } => format!("it failed: {}", first_line(&why)),
            other => format!("it is no longer running ({other:?})"),
        };
        let why = format!("the fixer `{fixer}` ended without a fix branch up for review - {ended}");
        if p.mv(
            r,
            r.state,
            Move::new(p.me, why.clone()).set("failure", why.clone()),
        )? {
            out.moved = true;
        }
    }

    // ---- Collect: verdicts, deaths, and reviewers whose row moved on without them.
    let mut still: Vec<String> = Vec::new();
    let now = now_ms();
    for open in p.desk.open(p.host) {
        let child = open.child.clone();
        // A Claude reviewer is a PROCESS the pool holds, not a child of this daemon's session
        // runner: the two are asked different questions, and only one of them has a desk verdict.
        let runs = p.claude.filter(|runs| runs.owns(&child));
        let Some(r) = p.store.review_row(&open.entry_id)? else {
            p.stop(&child, now);
            out.moved = true;
            continue;
        };
        let ours = r.state == ReviewState::Reviewing
            && r.owner == p.me
            && r.reviewer.as_deref() == Some(child.as_str());
        if !ours {
            // A deadline, a person, or a recovery moved the row: the reviewer judges nothing now.
            p.stop(&child, now);
            out.moved = true;
            continue;
        }
        if let Some(said) = p.desk.take_verdict(&child) {
            out.moved = true;
            verdict(p, &r, &child, &open.req, said)?;
            continue;
        }
        if let Some(runs) = runs {
            match runs.poll(&child, r.deadline_ms, now) {
                claude::Polled::Running => still.push(child),
                claude::Polled::Verdict(answer) => {
                    out.moved = true;
                    // The conversation is kept for the next head - and the run's handle ends with
                    // it, whatever the store says about the row itself.
                    p.keep_the_conversation(&r, answer.session_id.as_deref())?;
                    verdict(p, &r, &child, &open.req, answer.verdict)?;
                }
                // A run that ended without `structured_output`, and a run the queue ended at its
                // time limit: neither judged anything, and both are one attempt spent. A limit of
                // the run's own MODEL is not: the CLI names the instant in its own words
                // (`Claude AI usage limit reached|<epoch>`, which `read_stdout` copies onto the row),
                // so the row waits to it and spends nothing.
                claude::Polled::Failed(why) | claude::Polled::TimedOut(why) => {
                    out.moved = true;
                    p.keep_the_conversation(&r, None)?;
                    if claude::no_conversation(&why) {
                        p.store.forget_claude_conversation(&r.id)?;
                    }
                    match model_limit::reset_in_run_words(&why, now_ms()) {
                        Some(reset_ms) => {
                            p.wait_for_claude_limit(&r, reset_ms)?;
                        }
                        None => {
                            p.attempt_failed(&r, why)?;
                        }
                    }
                }
            }
            continue;
        }
        // A reviewer whose own session row says it is parked on a usage limit is waiting, not
        // failing: record the wait to its reset and let the queue claim it again then.
        if let Some(limit) = model_limit::the_parked_limit(p.store, &child, now) {
            out.moved = true;
            let _ = p.wait_for_limit(&r, &limit)?;
            p.stop(&child, now);
            continue;
        }
        match p.runner.collect(&child, std::time::Duration::ZERO) {
            TaskStatus::Running { .. } => still.push(child),
            TaskStatus::Done { .. } => {
                out.moved = true;
                p.attempt_failed(
                    &r,
                    format!(
                        "the reviewer `{child}` answered without handing a verdict in \
                         (`review_verdict` is the only door one goes through); its reply is in its \
                         own session and is not evidence"
                    ),
                )?;
            }
            TaskStatus::Failed { why } => {
                out.moved = true;
                // A reviewer reopened on a session whose first turn never wrote `#t0` cannot
                // reopen it; start a fresh one rather than charging an attempt for a missing file.
                if why.contains("not found: transcript") && why.contains("#t0") {
                    p.restart_fresh(&r, &child, &why, &mut still)?;
                    continue;
                }
                // A machine that refused the placement is not a verdict: nothing was judged, so
                // no attempt is counted and the review starts here.
                let on_host = p.machines.where_is(&child).flatten();
                match on_host {
                    Some(host) if placement_refused(&why, &host) => {
                        p.machines.mark_down(Some(&host), why.clone());
                        p.raise(
                            &r.repository,
                            "queue_reviewer_fell_back",
                            format!(
                                "the reviewer of `{}` could not be placed on {host} - {} - so it \
                                 runs on this machine instead. No attempt was counted, and {host} \
                                 is out of the pool until the next pass.",
                                r.branch,
                                capacity::gist(&why)
                            ),
                        );
                        out.moved |= p.retry_locally(&r, &host, &why, &mut still)?;
                    }
                    _ => match capacity::vm_capacity(&why) {
                        // No free slot is a wait, not an attempt (see `capacity`).
                        Some(cap) => {
                            p.wait_for_slot(&r, &cap)?;
                        }
                        None => {
                            // A model that refused with a limit and a named reset is a wait too:
                            // nothing was judged, and three refusals would block a branch nobody
                            // looked at. The child's own row says so - see [`model_limit`].
                            match model_limit::the_reviewers_limit(p.store, &child, now_ms()) {
                                Some(limit) => {
                                    p.wait_for_limit(&r, &limit)?;
                                }
                                None => {
                                    if let Some(reset_ms) =
                                        model_limit::reset_in_failure_words(&why, now_ms())
                                    {
                                        let limit = model_limit::ModelLimit {
                                            model: "the reviewer's model".into(),
                                            reset_ms,
                                        };
                                        p.wait_for_limit(&r, &limit)?;
                                    } else if model_limit::is_quota_class_loss(&why) {
                                        p.wait_for_quota(&r, &why)?;
                                    } else {
                                        p.attempt_failed(
                                            &r,
                                            format!("the reviewer `{child}` failed: {why}"),
                                        )?;
                                    }
                                }
                            }
                        }
                    },
                }
            }
            TaskStatus::Unknown => {
                out.moved = true;
                p.attempt_failed(
                    &r,
                    format!("the reviewer `{child}` vanished without a verdict"),
                )?;
            }
            // A reviewer whose own job was killed with its substrate finished its turn, but what
            // it was doing did not: no verdict came through the one door there is, so this is a
            // failed attempt with the reason.
            TaskStatus::Killed { why, .. } => {
                out.moved = true;
                p.attempt_failed(
                    &r,
                    format!("the reviewer `{child}` finished with a job killed under it: {why}"),
                )?;
            }
        }
    }
    p.desk.keep(p.host, &still);
    // Every reviewer no longer on the desk has freed its place. See [`ReviewHosts::keep`].
    p.machines.keep(&still);
    // And a Claude run nobody is waiting for any more is ended with SIGINT, once, and dropped when
    // its process is gone - the same rule as a child, with a process's own way of ending.
    if let Some(runs) = p.claude {
        runs.keep(&still, now);
    }
    // A host that failed this pass is asked again next one - a reboot is minutes, and a queue
    // that never retried would run on this machine for ever.
    p.machines.end_pass();
    Ok(out)
}

/// Was this failure the machine rather than the review? A remote placement that cannot be made
/// fails at its open with a sentence opening `placing this session on <host>`. Nothing was judged,
/// so it is not an attempt.
pub fn placement_refused(why: &str, host: &str) -> bool {
    why.contains(&format!("placing this session on {host}"))
}

/// The directory a review's clone lives in, under the temp dir - one per review, named
/// `review-<row id>` ([`start_reviewer`]). A `const` because two places spell it
pub const CLONES_DIR: &str = "letibot-review-clones";

/// The clause a review waiting for its TREE leads its move (and `failure`) with - what the queue's
/// claim reads to hold the row until its not-before time, and what [`Pool::tree_waits`] counts. It is
/// a wait of its own and never [`capacity::WAITING_FOR_SLOT`]: a busy disk is not a busy VM.
pub const WAITING_FOR_TREE: &str = "waiting for the reviewer's tree";

/// How long a tree in the clone directory is left alone once its row is dead - see
/// [`sweep_clones`].
pub const CLONE_GRACE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The row a tree in the clone directory belongs to, or `None` for a name that is not a
/// review's at all - the three spellings [`git::clone_branch`] and its history write *
/// `review-<id>-<pid>-<n>` - the tree ONE ATTEMPT works in (this build) *
fn review_id(name: &str) -> Option<&str> {
    let name = name.strip_suffix(".tmp").unwrap_or(name);
    let name = name.strip_prefix('.').unwrap_or(name);
    let rest = name.strip_prefix("review-")?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut fields = rest.rsplitn(3, '-');
    let n = fields.next().unwrap_or_default();
    let pid = fields.next().unwrap_or_default();
    match fields.next() {
        Some(id) if !id.is_empty() && digits(pid) && digits(n) => Some(id),
        _ => Some(rest),
    }
}

/// The trees no reviewer can be in.
fn sweep_clones(p: &Pool) {
    sweep_clones_with(p, CLONE_GRACE)
}

/// [`sweep_clones`] with the grace named - so a test can say *the row rule* and *the grace* apart
/// which is the only way either of them can be asserted on its own.
fn sweep_clones_with(p: &Pool, grace: std::time::Duration) {
    if p.clones.file_name().is_none_or(|n| n != CLONES_DIR) {
        return;
    }
    let Ok(rows) = p.store.review_rows(None) else {
        return;
    };
    let mut live: std::collections::HashSet<String> = rows
        .iter()
        .filter(|r| matches!(r.state, ReviewState::Waiting | ReviewState::Reviewing))
        .map(|r| r.id.clone())
        .collect();
    for open in p.desk.open(p.host) {
        live.insert(open.entry_id);
    }
    let Ok(entries) = std::fs::read_dir(&p.clones) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(id) = review_id(&name) else {
            continue;
        };
        if live.contains(id) {
            continue;
        }
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        // Younger than the grace is kept, and an age that cannot be read is kept too: the store's
        // word about a row is not worth a tree that may still be being written.
        if age_of(&path).is_none_or(|age| age < grace) {
            continue;
        }
        let _ = std::fs::remove_dir_all(&path);
    }
}

/// How long ago `path`'s own entry last changed, or `None` when that cannot be read (an mtime in
/// the future included - a clock that went backwards is not evidence of age).
fn age_of(path: &Path) -> Option<std::time::Duration> {
    let at = std::fs::metadata(path).ok()?.modified().ok()?;
    std::time::SystemTime::now().duration_since(at).ok()
}

/// Start one reviewer: which KIND of reviewer this project reviews with, then where it runs, on
/// what tree, with which prompt.
fn start_reviewer(p: &Pool, r: &ReviewRow, local_only: bool) -> Result<Started, CouldNotStart> {
    start_or_reopen(p, r, local_only, None)
}

/// [`start_reviewer`], or with `reopen` the stored session of a letibot reviewer brought back
/// under its own id. A Claude reviewer has no session to reopen: its run resumes its conversation.
fn start_or_reopen(
    p: &Pool,
    r: &ReviewRow,
    local_only: bool,
    reopen: Option<&str>,
) -> Result<Started, CouldNotStart> {
    let repo = PathBuf::from(&r.repository);
    // The kind is the project's: a `[queue.claude]` table makes its reviewers headless `claude -p`
    // runs, and a project without one keeps the letibot child this queue has always started.
    let settings = (p.settings)(&repo).map_err(|why| {
        CouldNotStart::Runner(format!(
            "the project's `[queue]` settings could not be read, so the queue cannot say which kind \
             of reviewer to start: {why}"
        ))
    })?;
    match (settings.claude, p.claude) {
        (Some(claude), Some(runs)) => start_a_claude_run(p, r, &claude, runs, &repo),
        (Some(_), None) => Err(CouldNotStart::Runner(
            "this project's reviewers are headless `claude -p` runs (`[queue.claude]`), and this \
             daemon holds no runner for one"
                .to_string(),
        )),
        (None, _) => start_a_session(p, r, &repo, local_only, reopen),
    }
}

/// The tree a reviewer works in: a detached clone of the entry's repository at the head the row
/// names, proved to be at that head before anything is given it.
fn clone_at(p: &Pool, r: &ReviewRow, repo: &Path, what: &str) -> Result<PathBuf, CouldNotStart> {
    let stem = p.clones.join(format!("review-{}", r.id));
    let dir = git::clone_branch(repo, what, &r.head_sha, &stem).map_err(CouldNotStart::Tree)?;
    match git::rev_parse(&dir, "HEAD") {
        Some(sha) if sha == r.head_sha => Ok(dir),
        other => Err(CouldNotStart::Tree(format!(
            "the tree `{}` is {}, and the row is about {}",
            dir.display(),
            match other {
                Some(sha) => format!("at {sha}"),
                None => "not a checkout git can name".to_string(),
            },
            r.head_sha
        ))),
    }
}

/// The branch the row is about - the target itself for a red tip, the child's branch for a review.
fn what_a_row_is_about(r: &ReviewRow) -> String {
    if r.kind == ReviewKind::Target {
        r.target.clone()
    } else {
        r.branch.clone()
    }
}

/// The base a reviewer is GIVEN, asked now rather than read off the row: `merge-base <target>
/// <head>` in the entry's own repository. The row's `base_sha` answers the same question once, at
/// enqueue, and is never asked again; once the target has taken commits of its own under the branch
/// the two part company, and a reviewer handed the row's old answer reads `base..head` and finds
/// the target's work listed as though it were the author's. The row's field is kept beside it (as
/// `cut_from`) so the brief can say which is which. `None` when git cannot name a base, which is a
/// red target row (its head IS the target's tip, so its base is the red commit's parent by design)
/// or a sha this repository no longer carries.
pub fn the_base_now(repo: &Path, r: &ReviewRow) -> Option<String> {
    if r.kind == ReviewKind::Target {
        return None;
    }
    git::merge_base(repo, &r.target, &r.head_sha)
}

/// The [`ReviewRequest`] one reviewer of this row is asked with, and stamped with afterwards: the
/// head the row names, and the base asked of git NOW, falling back to the row's own field when git
/// cannot answer.
fn request_of(repo: &Path, r: &ReviewRow, cwd: String) -> ReviewRequest {
    let base_now = the_base_now(repo, r);
    // The base a diff is read from, in the same order the prompt and the commands use it: the fresh
    // merge base, or the row's own cut point when git named none.
    let from = base_now.clone().unwrap_or_else(|| r.base_sha.clone());
    // What this change did to the tests that already existed. This is a QUESTION for the
    // reviewer, not a gate. A diff git would not answer is NOT "nothing changed": the reason rides on
    // `unreadable`, and the brief then says the list is INCOMPLETE and tells the reviewer to read the
    // diff for themselves, rather than showing an empty list that reads as a clean change.
    let test_changes = if from.trim().is_empty() {
        TestChanges::default()
    } else {
        testchange::detect(repo, &from, &r.head_sha)
            .map(TestChanges::from)
            .unwrap_or_else(|why| TestChanges {
                changes: Vec::new(),
                unreadable: vec![why],
            })
    };
    ReviewRequest {
        brief: r.brief.clone(),
        branch: r.branch.clone(),
        // The base the diff runs from: the fresh merge base when git named one, and EMPTY when it
        // did not - a red-target row (whose base is the red commit's parent by design) or a
        // repository that could not answer. Empty is what tells the prompt not to print a
        // merge-base label over a sha that is only the row's cut point. `cut_from` is the row's field
        // either way, and the prompt says it only when the two part company.
        base_sha: base_now.unwrap_or_default(),
        cut_from: r.base_sha.clone(),
        head_sha: r.head_sha.clone(),
        cwd,
        test_changes,
    }
}

/// A Claude Code reviewer: a process on THIS machine, in the queue's own clone - it judges the same
/// tree a letibot reviewer would, and answers the same verdict through the same row.
fn start_a_claude_run(
    p: &Pool,
    r: &ReviewRow,
    settings: &claude::Settings,
    runs: &claude::Runs,
    repo: &Path,
) -> Result<Started, CouldNotStart> {
    let what = what_a_row_is_about(r);
    let dir = clone_at(p, r, repo, &what)?;
    let req = request_of(repo, r, dir.display().to_string());
    let prompt = {
        let shaped = p.layers.and_then(|l| l.brief(&req));
        match r.kind {
            ReviewKind::Branch => claude::prompt(&req, shaped.as_ref()),
            ReviewKind::Target => red_target_prompt_with(
                &req,
                &r.target,
                letibot_tools::gatekeeper::Door::StructuredOutput,
                shaped.as_ref(),
            ),
        }
    };
    // The conversation this review already has, if any: a re-review of a new head continues it
    // (`--resume <id>`) instead of making the reviewer read the branch from nothing.
    let resume = p
        .store
        .claude_review(&r.id)
        .map_err(|e| {
            CouldNotStart::Runner(format!(
                "the review's Claude conversation could not be read: {e}"
            ))
        })?
        .and_then(|c| c.session_id);
    let fresh = match resume {
        Some(_) => None,
        None => claude::fresh_session_id(),
    };
    let handle = runs
        .start_with(
            &r.id,
            settings,
            &prompt,
            &dir,
            resume.as_deref(),
            fresh.as_deref(),
        )
        .map_err(CouldNotStart::Runner)?;
    // The run is in the store before its row says so, because the row's handle is what tells the
    // queue's liveness check that this reviewer is a process and not a session.
    p.store
        .put_claude_review(
            &r.id,
            &r.repository,
            &r.branch,
            fresh.as_deref(),
            Some(&handle),
            now_ms(),
        )
        .map_err(|e| {
            runs.stop(&handle, now_ms());
            CouldNotStart::Runner(format!(
                "the review's Claude run could not be recorded: {e}"
            ))
        })?;
    Ok(Started {
        handle,
        req,
        machine: None,
    })
}

/// A letibot reviewer: a `gatekeeper`-seated child of the queue's session, on this machine or a
/// declared host, in a checkout of the head it judges.
fn start_a_session(
    p: &Pool,
    r: &ReviewRow,
    repo: &Path,
    local_only: bool,
    reopen: Option<&str>,
) -> Result<Started, CouldNotStart> {
    let pool = p.reviewer_hosts.as_deref();
    let chosen = if local_only {
        p.machines.choose_local()
    } else {
        p.machines.choose(pool)
    };
    let mut spec = TaskSpec {
        role: "gatekeeper".into(),
        placement: p.placement.placement(),
        // An ASK and not a default: `[queue] reviewers` is this project's own answer to where its
        // reviewers run, and its default is `host`. `[seat] default` is what a child NOBODY placed
        // gets, and a reviewer is placed by the queue.
        placement_asked: true,
        // The reviewer's declared skills, from `[queue] reviewer_skills` - the one seat nobody
        // types a brief for, so its instructions are configured rather than asked for.
        skills: p.reviewer_skills.to_vec(),
        // Whose branch this is: a reviewer takes the point of the session that put it up when
        // that one runs at `allow-all` here, which is the runner's question. A red-target row
        // names no session, and that reviewer keeps the queue's point.
        point_of: (!r.session_id.is_empty()).then(|| r.session_id.clone()),
        ..Default::default()
    };
    let mut machine: Option<hosts::Machine> = None;
    // The branch the row is about - the target itself for a red tip, the child's branch for a review
    // - and the head as the queue read it when it claimed the row.
    let what = what_a_row_is_about(r);
    // A full pool is a wait, asked before the clone so a row that waits leaves no tree behind.
    // A VM placement clones inside the boot and asks nothing here.
    let chosen = if matches!(p.placement, ReviewerPlacement::Vm) {
        None
    } else {
        match chosen {
            Some(m) => Some(m),
            None => return Err(CouldNotStart::Full(pool_full_sentence(p, pool))),
        }
    };
    // The tree is proved before a child is given it.
    let dir = clone_at(p, r, repo, &what)?;
    let cwd = match p.placement {
        ReviewerPlacement::Vm => {
            // A VM is booted on the clone; inside it there is no absolute path to name.
            spec.vm_source = Some(dir);
            String::new()
        }
        ReviewerPlacement::Host | ReviewerPlacement::NoVm { .. } => {
            let chosen = chosen.expect("a host placement is placed before its tree is made");
            let cwd = match &chosen.name {
                Some(host) => {
                    // The child's own `open` bundles this clone to the host. No worktree and no
                    // cwd: a path from here would name one that machine does not have.
                    spec.placement = letibot_tools::builtins::task::Placement::Remote(host.clone());
                    spec.vm_source = Some(dir);
                    String::new()
                }
                None => {
                    // The child's workspace and the `cwd` its prompt names are one path: the
                    // branch at the head it judges, never the operator's tree.
                    let at = dir.display().to_string();
                    spec.worktree = Some(WorktreePlacement {
                        path: at.clone(),
                        branch: what,
                        base_sha: r.base_sha.clone(),
                        main_tree: false,
                    });
                    at
                }
            };
            machine = Some(chosen);
            cwd
        }
    };
    let req = request_of(repo, r, cwd);
    let prompt = {
        let shaped = p.layers.and_then(|l| l.brief(&req));
        match r.kind {
            ReviewKind::Branch => {
                letibot_tools::gatekeeper::review_prompt_with(&req, Door::Tool, shaped.as_ref())
            }
            ReviewKind::Target => {
                red_target_prompt_with(&req, &r.target, Door::Tool, shaped.as_ref())
            }
        }
    };
    let handle = match reopen {
        Some(id) => p.runner.reopen(id, &prompt, &spec),
        None => p.runner.start(&prompt, &spec),
    }
    .map_err(CouldNotStart::Runner)?;
    Ok(Started {
        handle,
        req,
        machine,
    })
}

/// A claimed row whose reviewer runs nowhere here - its daemon stopped, or the queue's session was
/// reopened - gets that reviewer back on its stored session. A fresh reviewer only when the stored
/// one cannot be reopened, and either way no attempt is counted: nothing was judged.
fn reseat(p: &Pool, r: &ReviewRow, child: &str) -> Result<Option<String>, StoreError> {
    let process = p
        .store
        .claude_review(&r.id)?
        .is_some_and(|c| c.handle.as_deref() == Some(child));
    let reopened = match process {
        true => Err(CouldNotStart::Runner(format!(
            "`{child}` was a Claude run, which has no session to reopen"
        ))),
        false => start_or_reopen(p, r, false, Some(child)),
    };
    let (started, why) = match reopened {
        Ok(started) => {
            let why = format!(
                "reviewer {child} reopened on its stored session at {}",
                r.head_sha
            );
            (started, why)
        }
        Err(CouldNotStart::Runner(refused)) => match start_reviewer(p, r, false) {
            Ok(started) => {
                let why = format!(
                    "reviewer {child} could not be reopened ({refused}), so reviewer {} started \
                     on {}",
                    started.handle, r.head_sha
                );
                (started, why)
            }
            Err(CouldNotStart::Full(why)) => return p.wait_for_room(r, why).map(|_| None),
            Err(CouldNotStart::Tree(why)) => return p.wait_for_tree(r, why).map(|_| None),
            Err(CouldNotStart::Runner(why)) => {
                return p
                    .attempt_failed(
                        r,
                        format!("a reviewer for `{}` could not start: {why}", r.branch),
                    )
                    .map(|_| None);
            }
        },
        Err(CouldNotStart::Full(why)) => return p.wait_for_room(r, why).map(|_| None),
        Err(CouldNotStart::Tree(why)) => return p.wait_for_tree(r, why).map(|_| None),
    };
    let Started {
        handle,
        req,
        machine,
    } = started;
    if p.mv(
        r,
        ReviewState::Reviewing,
        Move::new(p.me, why)
            .owned_by(p.me)
            .set("reviewer", handle.clone()),
    )? {
        if let Some(m) = &machine {
            p.machines.started(&handle, m);
        }
        p.desk.opened(p.host, &handle, &r.id, req);
        Ok(Some(handle))
    } else {
        p.stop(&handle, now_ms());
        Ok(None)
    }
}

/// A reviewer that started, and the machine a `host` placement sent it to (the per-host cap
/// counts it until it is collected).
struct Started {
    handle: String,
    req: ReviewRequest,
    machine: Option<hosts::Machine>,
}

/// What a full pool says: each machine it looked at and what it said.
fn pool_full_sentence(p: &Pool, pool: Option<&[String]>) -> String {
    let said: Vec<String> = p
        .machines
        .machines(pool)
        .iter()
        .map(|m| match (m.spare, &m.why) {
            (Some(spare), _) => format!("{}: {spare:.1} spare core(s)", m.label()),
            (None, Some(why)) => format!(
                "{}: {}",
                m.label(),
                letibot_transcript::text::clip_chars(why, 120)
            ),
            (None, None) => format!("{}: not asked yet", m.label()),
        })
        .collect();
    format!(
        " - every machine this project's reviewers may use is full or busy ({}), so the review \
         waits instead of spending an attempt",
        said.join("; ")
    )
}

/// Why a reviewer could not be started - and the two arms are different KINDS of fact
/// which is the whole of it: one is a machine that answered, the other a judgement about
/// the branch. A [`CouldNotStart::Tree`] waits ([`Pool::wait_for_tree`])
enum CouldNotStart {
    /// The tree could not be MADE - a clone that failed, or a finished clone that could not be put
    /// at its name: a busy disk, a filesystem, another daemon cloning the same row.
    Tree(String),
    /// The runner would not start the child - placement, firecode, the seat.
    Runner(String),
    /// Every machine the placement may use is full: a wait, not an attempt.
    Full(String),
}

/// The red target's reviewer is told what its verdict MEANS - the tip is broken, so
/// `reject` is *the code is broken*, which opens a fix branch through the queue when the
/// project's policy is `fix` `accept` is *the red is not in the code* (a flake, the
pub fn red_target_prompt(req: &ReviewRequest, target: &str) -> String {
    red_target_prompt_with(req, target, Door::Tool, None)
}

/// [`red_target_prompt`] for a reviewer whose verdict goes through `door` and whose brief a
/// `review_brief` layer shaped: the same review, with the one sentence that names where the verdict
/// is handed in said the way that reviewer can obey it.
pub fn red_target_prompt_with(
    req: &ReviewRequest,
    target: &str,
    door: Door,
    shaped: Option<&letibot_plugin::review::Brief>,
) -> String {
    let hand_in = match door {
        Door::Tool => "hand your verdict in with `review_verdict`",
        Door::StructuredOutput => "hand your verdict in as this run's structured output",
    };
    format!(
        "{}\n\nTHIS REVIEW IS DIFFERENT: it is not a branch asking to land. `{target}` itself is RED \
         at {head}: its own merge gate fails there, and the merge queue lands nothing until it is \
         green again. What failed, and how, is the ask above. Find what in `{target}`'s recent \
         history broke it — `git log --oneline -20 {head}` and `git show SHA` are your tools — \
         and {hand_in}, where the words mean:\n\
         - `reject`: the code at {head} is broken. Say which commit and why in `reasons`; a fix \
         branch is opened from your reasons and goes through the queue like any other.\n\
         - `accept`: the code is sound and the red is not in it (a flaky test, the machine). The \
         tip is gated again.\n\
         - `needs_human`: you cannot tell; the operator is asked.",
        letibot_tools::gatekeeper::review_prompt_with(req, door, shaped),
        head = req.head_sha,
    )
}

/// A verdict handed in - moved onto the row conditionally, and acted on. `asked` is the desk's own
/// record of what this reviewer was GIVEN (its tree, its head, its base), and it is read before the
/// verdict is: see the check below. The stamp the verdict leaves is `asked`'s, not the row's, so the
/// books name the tree that was actually judged.
fn verdict(
    p: &Pool,
    r: &ReviewRow,
    child: &str,
    asked: &ReviewRequest,
    said: letibot_tools::gatekeeper::Submission,
) -> Result<(), StoreError> {
    // The queue's `review_verdict` floor, applied before anything reads the decision, through the
    // strictest rung: a layer can park a branch the reviewer would land, never land one it refused.
    // The reason is written on the row, so a moved verdict has a sentence someone can act on.
    let mut said = said;
    if let Some(layers) = p.layers {
        let floored =
            letibot_tools::gatekeeper::floored(said.decision, layers.floor(said.decision));
        if floored != said.decision {
            said.reasons.push(format!(
                "the queue's `review_verdict` layer requires at least `{}`, so this review does \
                 not land: the reviewer's verdict was `{}`",
                floored.as_str(),
                said.decision.as_str()
            ));
            said.decision = floored;
        }
    }
    // A verdict about a tree that is not there is not a verdict about the branch: a reviewer whose
    // clone was removed under it answers `cannot_decide`. An empty cwd is a reviewer on another
    // machine, so there is no tree here to have gone away.
    let req_cwd = asked.cwd.as_str();
    let tree = Path::new(&req_cwd);
    let there = req_cwd.is_empty()
        || (tree.is_dir()
            && std::fs::read_dir(tree)
                .map(|mut d| d.next().is_some())
                .unwrap_or(false));
    if !there {
        let why = format!(
            "the review environment went away under the reviewer: the tree it was given (`{}`) is \
             {} and the row is about {}. Nothing about the branch was judged — this is our \
             machinery, not the code — so the review is tried again in a fresh tree",
            tree.display(),
            if tree.is_dir() {
                "empty".to_string()
            } else {
                "gone".to_string()
            },
            r.head_sha
        );
        p.wait_for_tree(r, why)?;
        return Ok(());
    }
    let by = format!("reviewer:{child}");
    // The tree THIS verdict is about: the head the reviewer was handed, and the base it was told to
    // diff from. Not the row's fields read again now: a branch that moved while its reviewer worked
    // would otherwise be stamped with a commit nobody looked at, and an accept on the head judged
    // and an accept on the head that has since landed would read identically in the books. An empty
    // head in the request means "the branch as it is", and then the row's head is the honest answer.
    let judged_sha = if asked.head_sha.trim().is_empty() {
        r.head_sha.clone()
    } else {
        asked.head_sha.clone()
    };
    // The base the reviewer was TOLD to diff from - the merge base git named, or the row's own cut
    // point when it named none - because that is the tree the verdict is about. Not `base_sha` bare:
    // a red-target row's is empty by design, and an empty stamp would say the verdict judged no base
    //.
    let judged_base = asked.diff_from().to_string();
    // A second opinion on a head that is not the row's current one is said as one, in the words the
    // operator and the session both read.
    let moved = judged_sha != r.head_sha;
    // A flagged test the reviewer answered NOTHING about is not a verdict the queue can take: it has
    // judged the branch without the one thing it was asked about. That is a question for a person, so
    // the decision becomes `needs_human` and the row goes to the operator - not a refusal of the
    // author, who has done nothing since the last verdict.
    if let Some(gate) = test_gate(asked, &said) {
        let unanswered = test_change_names(&gate.unanswered);
        if !unanswered.is_empty() {
            // FIRST, not last: the operator's raise line quotes the row's FIRST reason, and this one
            // is why the row stops - the reviewer's own reasons said it accepted.
            said.reasons.insert(0, format!("the reviewer answered nothing about the tests this change deletes, renames or rewrites: {unanswered}. Each existed at the base, and a rewrite that goes unjudged is the one thing a green suite cannot catch: a person has to say whether the behaviour change was meant."));
            said.decision = Decision::NeedsHuman;
        }
    }
    // The reviewer's own reasons in one line: what an acceptance, a refusal and a raise all quote.
    // Read before the sentences this pass adds, so what a verdict is said to rest on is what the
    // reviewer said.
    let reasons_line = said.reasons.join("; ");
    // A `restore` stops the landing whatever the rest of the verdict says: the reviewer is saying a
    // person asked for the behaviour the test pinned, and it was removed. The sentence naming it goes
    // into the reasons the ROW carries - the move's `why` is one line, and both a person reading the
    // row and the author reading their refusal read the reasons. The operator hears of it under its own
    // code besides: a refused test is the kind of thing a queue that goes green swallows.
    let restore_names = test_gate(asked, &said)
        .map(|g| test_change_names(&g.restore))
        .unwrap_or_default();
    if !restore_names.is_empty() {
        said.reasons.push(format!("RESTORE the test: {restore_names}. The reviewer judged the removal wrong, and a landing does not pass over a `restore` - put the test back, or make the case that the behaviour it pinned is no longer wanted and get that agreed."));
    }
    let reasons = serde_json::to_string(&said.reasons).unwrap_or_else(|_| "[]".into());
    let files = serde_json::to_string(&said.looked_at.files).unwrap_or_else(|_| "[]".into());
    let commands = serde_json::to_string(&said.looked_at.commands).unwrap_or_else(|_| "[]".into());
    let judged = |word: &str, why: String| {
        let mv = Move::new(&by, why)
            .owned_by(p.me)
            .set("owner", "")
            .clear("deadline_ms")
            .set("verdict", word)
            .set("verdict_by", by.clone())
            .set("reviewed_sha", judged_sha.clone())
            .set("reasons_json", reasons.clone())
            .set("files_json", files.clone())
            .set("commands_json", commands.clone());
        if judged_base.trim().is_empty() {
            mv.clear("reviewed_base")
        } else {
            mv.set("reviewed_base", judged_base.clone())
        }
    };
    if !restore_names.is_empty() {
        let names = restore_names;
        let why = format!(
            "refused at {judged_sha} by {by}: this change removes a test the reviewer says must \
             stand ({names}){}",
            if reasons_line.is_empty() {
                String::new()
            } else {
                format!(": {reasons_line}")
            }
        );
        if p.mv(r, ReviewState::Rejected, judged("reject", why.clone()))? {
            // The author reads the RESTORE sentence beside the reviewer's own words: `said.reasons`
            // has carried it since a few lines above.
            deliver_refusal(p, r, &said.reasons);
            p.raise(
                &r.repository,
                "queue_test_restore",
                format!(
                    "`{}` is refused: a reviewer says the change removes a test that should \
                     stand - {names}. The author was told to restore it, and nothing lands over \
                     a `restore`: `/queue restart {}` asks again once the test is back.",
                    r.branch, r.id
                ),
            );
        }
        return Ok(());
    }
    match (r.kind, said.decision) {
        (ReviewKind::Branch, Decision::Accept) => {
            let merge_id = format!("m-{}-{}", r.id, now_ms());
            let why = format!(
                "accepted at {} by {by}{}{}",
                judged_sha,
                if moved {
                    format!(
                        ", and the row is at {} now, which this verdict is NOT about",
                        r.head_sha
                    )
                } else {
                    String::new()
                },
                if reasons_line.is_empty() {
                    String::new()
                } else {
                    format!(": {reasons_line}")
                }
            );
            if p.store.approve_review(
                &r.id,
                &Approval {
                    expect: ReviewState::Reviewing,
                    expect_owner: Some(p.me.to_string()),
                    reviewed_sha: judged_sha.clone(),
                    reviewed_base: judged_base.clone(),
                    by: by.clone(),
                    reasons: said.reasons.clone(),
                    files: said.looked_at.files.clone(),
                    commands: said.looked_at.commands.clone(),
                    why: why.clone(),
                    merge_id: merge_id.clone(),
                },
                now_ms(),
            )? {
                p.announce("review", &r.id, "approved", &why);
                p.announce("merge", &merge_id, "queued", &why);
            }
        }
        (ReviewKind::Branch, Decision::Reject) => {
            let why = format!(
                "rejected at {} by {by}{}: {reasons_line}",
                judged_sha,
                if moved {
                    format!(
                        ", and the row is at {} now, which this verdict is NOT about",
                        r.head_sha
                    )
                } else {
                    String::new()
                }
            );
            if p.mv(r, ReviewState::Rejected, judged("reject", why))? {
                // A package-owned branch is told its own package first: it can be reopened, and
                // its round trips are bounded per branch. A branch no package owns, a spent
                // budget and a package nobody can reach all keep today's refusal.
                if !super::package::route_review(p, r, &said.reasons).handled() {
                    deliver_refusal(p, r, &said.reasons);
                }
            }
        }
        (_, Decision::NeedsHuman) => {
            let why = format!(
                "{by} could not decide at {}{}: {reasons_line}",
                judged_sha,
                if moved {
                    format!(
                        ", and the row is at {} now, which this verdict is NOT about",
                        r.head_sha
                    )
                } else {
                    String::new()
                }
            );
            if p.mv(
                r,
                ReviewState::CannotDecide,
                judged("needs_human", why.clone()),
            )? {
                p.raise(
                    &r.repository,
                    "queue_needs_human",
                    undecided_sentence(p, r, &by, &said.reasons),
                );
            }
        }
        (ReviewKind::Target, Decision::Accept) => {
            let why = format!(
                "{by} finds `{}` sound at {} — the red is not in the code ({reasons_line}); the tip \
                 is gated again",
                r.target, r.head_sha
            );
            if p.mv(r, ReviewState::Withdrawn, judged("accept", why))? {
                // Force a fresh gate of the tip on the queue's next pass.
                p.store.set_target_health(
                    &letibot_tokencore::store::TargetHealth {
                        repository: r.repository.clone(),
                        target: r.target.clone(),
                        sha: r.head_sha.clone(),
                        state: letibot_tokencore::store::HealthState::Gating,
                        checked_ms: now_ms(),
                        evidence: "the red tip's reviewer finds the code sound: gating it again"
                            .into(),
                        gate_steps: vec![],
                    },
                    &by,
                )?;
            }
        }
        (ReviewKind::Target, Decision::Reject) => {
            let why = format!(
                "{by} finds `{}` broken at {}: {reasons_line}",
                r.target, r.head_sha
            );
            if p.mv(r, ReviewState::Rejected, judged("reject", why.clone()))? {
                open_fix_branch(p, r, &said.reasons, &why)?;
            }
        }
    }
    Ok(())
}

/// A review that stops because its reviewer could not decide says THAT - the head, the
/// sentence the verdict turned on (the reviewer's own words, chosen, not paraphrased), how
/// many times reviewers could not decide on this branch and at which heads, and what the
fn undecided_sentence(p: &Pool, r: &ReviewRow, by: &str, reasons: &[String]) -> String {
    let heads = p
        .store
        .transitions("review", &r.id)
        .map(|h| capacity::undecided_heads(&h))
        .unwrap_or_default();
    notices::needs_human(r, by, &capacity::decisive_reason(reasons), &heads)
}

/// The reviewer of the red tip opens a fix branch, through the queue like any other, and the operator
/// is told - or, under a project's `red_target = "raise"`, only told.
fn open_fix_branch(
    p: &Pool,
    r: &ReviewRow,
    reasons: &[String],
    why: &str,
) -> Result<(), StoreError> {
    let repo = PathBuf::from(&r.repository);
    let policy = (p.settings)(&repo)
        .map(|s| s.red_target)
        .unwrap_or(RedTarget::Fix);
    if policy == RedTarget::Raise {
        p.raise(
            &r.repository,
            "target_red",
            format!(
                "EMERGENCY: {why}. This project's policy is `red_target = \"raise\"`: no fix branch \
                 was opened — the target needs a person's fix."
            ),
        );
        return Ok(());
    }
    // A fix is for the tip that is red NOW: a branch cut from a tip the target no longer has can
    // never land, so nothing is opened when the target has moved - and the reason is written on the
    // row, because a refusal nobody records is a review that looks like it did nothing.
    if let Some(tip) = git::branch_head(&repo, &r.target)
        && tip != r.head_sha
    {
        let why = format!(
            "no fix branch was opened: `{}` has moved from {} to {tip} since this reviewer was \
             sent at it, so the red it judged is superseded by {tip} and a branch cut from it could \
             never land. The tip at {tip} is gated, and reviewed if it is red too",
            r.target, r.head_sha
        );
        p.mv(
            &ReviewRow {
                state: ReviewState::Rejected,
                ..r.clone()
            },
            ReviewState::Rejected,
            Move::new(p.me, why),
        )?;
        return Ok(());
    }
    let short: String = r.head_sha.chars().take(8).collect();
    let brief = format!(
        "Fix `{target}`: its merge gate is RED at {head} in {repo}. The reviewer of the red tip \
         found: {reasons}\n\nThe gate's own words, at the end of its output:\n\n{ask}\n\nMake the \
         smallest change that turns the gate green, commit it on this branch, and finish. It goes \
         through the review queue and the merge queue like any other branch; while `{target}` is \
         red it is the only branch the merge queue lands.",
        target = r.target,
        head = r.head_sha,
        repo = r.repository,
        reasons = reasons.join("; "),
        ask = r.brief,
    );
    let spec = TaskSpec {
        role: "coder".into(),
        ..Default::default()
    };
    let wt = WorktreeSpec {
        slug: format!("fix-{}-{short}", r.target.replace('/', "-")),
        base: Some(r.head_sha.clone()),
        main_tree: false,
        repo: Some(r.repository.clone()),
        path: None,
        branch: None,
    };
    match p.runner.start_worktree(&brief, &spec, &wt) {
        Ok(h) => {
            let mv = Move::new(p.me, format!("fix branch `{}` opened by {}", h.placement.branch, h.handle))
                .set("fixes", h.handle.clone());
            p.mv(&ReviewRow { state: ReviewState::Rejected, ..r.clone() }, ReviewState::Rejected, mv)?;
            p.raise(
            &r.repository,
                "target_red",
                format!(
                    "EMERGENCY: {why}. A fix branch `{}` was opened by {} and goes through the \
                     queue; it is the only branch that lands while `{}` is red.",
                    h.placement.branch, h.handle, r.target
                ),
            );
        }
        Err(e) => p.raise(
            &r.repository,
            "target_red",
            format!("EMERGENCY: {why}. A fix branch could NOT be opened: {e}. A person has to fix `{}`.", r.target),
        ),
    }
    Ok(())
}

/// The word a refusal nobody heard is written down under, in the store's `queue_told` table: the row
/// whose complaints are owed to the first session that opens later. The head it judged is in the key,
/// so a re-review of a new head is a new debt.
pub const REFUSAL_OWED: &str = "refusal:";

/// How long a refusal nobody heard is owed. A branch rejected a week ago and never touched again is
/// the row's evidence, not a message: the door looks for a session still in the story.
pub const REFUSAL_OWED_MS: u64 = 24 * 60 * 60 * 1000;

fn owed_key(r: &ReviewRow) -> String {
    format!("{REFUSAL_OWED}{}:{}", r.head_sha, r.id)
}

/// The refusal goes back to the child that wrote the branch, or its root when the child is gone, then
/// to a live session of the branch's workspace; when nobody can be told it is written down, and
/// [`redeliver_refusals`] hands it to whoever opens next.
fn deliver_refusal(p: &Pool, r: &ReviewRow, reasons: &[String]) {
    let Err(tried) = hand_refusal(p, r, reasons) else {
        return;
    };
    // A refusal is the child's news, and a child whose daemon is gone comes back. The write is
    // the fact a later pass reads; `tell_once` is also what makes the operator's warning one row
    // per undelivered head rather than one per pass.
    let first = p.store.tell_once(&owed_key(r), now_ms()).unwrap_or(true);
    if first {
        p.raise(
            &r.repository,
            "refusal_undelivered",
            notices::refusal_undelivered(r, &tried.join("; ")),
        );
    }
}

/// Hand the refusal to the first session that will take it, and answer the session that did - or
/// every party that did not, in its own words, which is the evidence *told nobody* has to carry.
fn hand_refusal(p: &Pool, r: &ReviewRow, reasons: &[String]) -> Result<String, Vec<String>> {
    let to_child = notices::refused(r, reasons);
    let child = r.session_id.clone();
    let mut tried: Vec<String> = Vec::new();
    if !child.is_empty() {
        match (p.deliver)(&child, &to_child) {
            Ok(_) => return Ok(child),
            Err(e) => tried.push(format!("`{child}`: {e}")),
        }
    }
    let root = super::root_session(p.store, &child);
    if !root.is_empty() && root != child {
        let to_root = notices::refused_to_root(r, reasons, &child, &tried.join("; "));
        match (p.deliver)(&root, &to_root) {
            Ok(_) => return Ok(root),
            Err(e) => tried.push(format!("`{root}`: {e}")),
        }
    }
    match live_session_in_workspace(p, r, &child, &root) {
        Some((to, workspace)) => {
            let to_them =
                notices::refused_to_workspace(r, reasons, &child, &workspace, &tried.join("; "));
            match (p.deliver)(&to, &to_them) {
                Ok(_) => return Ok(to),
                Err(e) => tried.push(format!("`{to}`: {e}")),
            }
        }
        None => tried.push(format!(
            "no live top-level session of `{}` is open in this daemon",
            r.repository
        )),
    }
    Err(tried)
}

/// A refusal nobody heard is owed to whoever opens next: `deliver_refusal` wrote the debt down at
/// the verdict, and this is the other end, a pass that hands it to a session opened since. A row that
/// is no longer the verdict it was rejected with is owed nothing, and neither is a day-old one.
pub fn redeliver_refusals(p: &Pool) -> Result<usize, StoreError> {
    let mut handed = 0;
    let now = now_ms();
    for (key, told) in p.store.told_with_prefix(REFUSAL_OWED)? {
        let Some((head, id)) = key.trim_start_matches(REFUSAL_OWED).split_once(':') else {
            // Not a key this function wrote, and not one it can pay: forgotten, so a malformed
            // key cannot live here for ever.
            p.store.untell_prefix(&key)?;
            continue;
        };
        let Some(r) = p.store.review_row(id)? else {
            // A row the store does not have cannot be owed anything.
            p.store.untell_prefix(&key)?;
            continue;
        };
        let stands = r.state == ReviewState::Rejected && r.head_sha == head;
        if !stands || now.saturating_sub(told.at_ms) > REFUSAL_OWED_MS {
            p.store.untell_prefix(&key)?;
            continue;
        }
        if hand_refusal(p, &r, &r.reasons).is_ok() {
            p.store.untell_prefix(&key)?;
            handed += 1;
        }
    }
    Ok(handed)
}

/// The live session of the branch's workspace a refusal falls back to - the newest
/// top-level session of the repository `r` names, that this daemon holds, with its
/// workspace.
fn live_session_in_workspace(
    p: &Pool,
    r: &ReviewRow,
    child: &str,
    root: &str,
) -> Option<(String, String)> {
    let mut best: Option<(String, String, i64)> = None;
    for s in p.store.list_sessions().unwrap_or_default() {
        if s.parent_session_id.is_some_and(|parent| !parent.is_empty()) {
            continue;
        }
        if s.id == child || s.id == root || letibot_sessionlog::is_gatekeeper_session(&s.id) {
            continue;
        }
        // A row with no workspace cannot be said to be in the branch's.
        if s.workspace_root.is_empty() || !(p.live)(&s.id) {
            continue;
        }
        let in_workspace = super::repositories_of_workspace_cached(Path::new(&s.workspace_root))
            .iter()
            .any(|repo| repo == &r.repository);
        if !in_workspace {
            continue;
        }
        // Newest, by the store's own reading of a session's last activity - the same order the picker
        // lists them in.
        if best
            .as_ref()
            .is_none_or(|(_, _, ms)| s.last_activity_ms > *ms)
        {
            best = Some((s.id.clone(), s.workspace_root.clone(), s.last_activity_ms));
        }
    }
    best.map(|(id, workspace, _)| (id, workspace))
}

/// What an enqueue did: the row, and whether it is news - born, or put back in line by a head
/// nobody has judged. A row that was already in line answers `false`, so a second finish of one
/// child says nothing twice.
pub struct Enqueued {
    /// The row, or `None` for a child that left no branch of its own to land.
    pub row: Option<ReviewRow>,
    /// The row is new, or it was withdrawn and the branch has since moved past that head.
    pub news: bool,
}

/// A finished `task_start` child's branch, put up for review - the enqueue. The repository
/// is the worktree's own, the target is the project's, and the head is read now.
pub fn enqueue_finished(
    store: &Store,
    handle: &str,
    brief: &str,
    placement: &letibot_tools::builtins::task::WorktreePlacement,
    settings: &dyn Fn(&Path) -> Result<QueueSettings, String>,
    now: u64,
) -> Result<Enqueued, String> {
    if placement.main_tree {
        return Ok(Enqueued {
            row: None,
            news: false,
        });
    }
    let wt = Path::new(&placement.path);
    let repo = git::repo_of_worktree(wt).ok_or_else(|| {
        format!(
            "the worktree {} is not in a git repository, so `{}` has nowhere to land",
            placement.path, placement.branch
        )
    })?;
    let settings = settings(&repo).unwrap_or_default();
    let target = super::settings::target_for(&repo, &settings).unwrap_or_default();
    let head = match git::branch_head(&repo, &placement.branch) {
        Some(head) => head,
        None => {
            return Err(format!(
                "the branch `{}` is not in {} — `git rev-parse refs/heads/{}` answered nothing, \
                 so there is no head to review and nothing to land",
                placement.branch,
                repo.display(),
                placement.branch
            ));
        }
    };
    if !placement.base_sha.is_empty() && head == placement.base_sha {
        return Err(format!(
            "the branch `{}` has no commit of its own: its head is `{head}`, the base it was cut \
             from, so there is no change to review and nothing to land. A child placed in a VM \
             commits inside the VM's copy of the repository and this branch stays at its base; a \
             child whose work is not committed leaves the same branch. Commit on this host (or \
             re-run the child here) and enqueue it again",
            placement.branch
        ));
    }
    let fixes = store
        .review_rows(Some(&repo.display().to_string()))
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|r| r.kind == ReviewKind::Target && r.fixes.as_deref() == Some(handle))
        .map(|r| r.head_sha);
    let new = NewReview {
        id: handle.to_string(),
        repository: repo.display().to_string(),
        target: target.clone(),
        kind: ReviewKind::Branch,
        session_id: handle.to_string(),
        branch: placement.branch.clone(),
        worktree: Some(placement.path.clone()),
        base_sha: placement.base_sha.clone(),
        head_sha: head,
        brief: brief.to_string(),
        priority: if fixes.is_some() {
            MergePriority::Urgent
        } else {
            MergePriority::Subagent
        },
        fixes: fixes.clone(),
        evidence: match &fixes {
            Some(red) => format!("put up for review onto `{target}` — it fixes the red tip {red}"),
            None => format!("put up for review onto `{target}`"),
        },
    };
    let born = store
        .enqueue_review(&new, handle, now)
        .map_err(|e| format!("the review row for `{handle}` could not be written: {e}"))?;
    let Some(row) = store.review_row(handle).map_err(|e| e.to_string())? else {
        return Err(format!(
            "the review row for `{handle}` was written and read back as nothing"
        ));
    };
    // A row already there is not rewritten by the insert, and a WITHDRAWN one records a branch
    // that had nothing on it: a later commit is a head no reviewer has judged, and the row is
    // terminal, so this is the only door that can put the work back in line.
    if row.state == ReviewState::Withdrawn && row.head_sha != new.head_sha {
        let why = format!(
            "`{}` moved to {} after the row was withdrawn ({}), so the new head is put up for \
             review",
            new.branch, new.head_sha, row.evidence
        );
        store
            .move_review(
                handle,
                ReviewState::Withdrawn,
                ReviewState::Waiting,
                &Move::new("enqueue", why)
                    .set("head_sha", new.head_sha.clone())
                    .clear("verdict")
                    .clear("verdict_by")
                    .clear("reviewed_sha")
                    // A verdict that is gone names no base either: the next reader of
                    // `reviewed_base` must not find one for a head nobody judged.
                    .clear("reviewed_base")
                    .set("attempts", 0u32),
                now,
            )
            .map_err(|e| {
                format!("the review row for `{handle}` could not be put back in line: {e}")
            })?;
        let row = store.review_row(handle).map_err(|e| e.to_string())?;
        return Ok(Enqueued { row, news: true });
    }
    Ok(Enqueued {
        row: Some(row),
        news: born,
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod capacity_tests;

#[cfg(test)]
mod limit_tests;

#[cfg(test)]
mod claude_tests;

#[cfg(test)]
mod placement_tests;

#[cfg(test)]
mod reseat_tests;

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or_default()
}
