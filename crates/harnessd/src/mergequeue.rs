//! Review and merge are two separate queues, each with its own state and its own thread.
//! `settings` is a project's `[queue]` table; `lease` this daemon's claim on a repository's
//! queues

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use letibot_sessionlog::SessionEvent;
use letibot_tokencore::store::{MergeRow, ReviewRow, Store, StoreError};

pub mod base;
pub mod behind;
pub mod capacity;
pub mod carry;
pub mod desk;
pub mod enqueue;
pub mod explain;
pub mod gate;
pub mod gate_cache;
pub mod gate_firecode;
pub mod gate_host;
pub mod gate_tick;
pub mod git;
pub mod lease;
pub mod listen;
pub mod model_limit;
pub mod notices;
pub mod package;
pub mod review;
pub mod serve;
pub mod settings;
pub mod setup;
pub mod stuck;
pub mod verbs;
pub mod waits;
pub mod watch;

#[cfg(test)]
mod tests;

pub use git::{repo_of_workspace, repo_of_worktree, repo_root};

/// The clause a row waiting for its target to declare a gate leads with; the project's session
/// is told to propose one (`Harness::queue_notices`).
pub const WAITING_FOR_GATE: &str = "waiting for a merge gate";

/// The clause a blocked review leads with once it has been handed to its project's main
/// session; read off the row so the project is told once.
pub const HANDED_TO_PROJECT: &str = "handed to the project's main session";

/// The repository of the review or merge row `id` in the store at `path`, `None` when no row has
/// that id.
pub fn repository_of_row(path: &Path, id: &str) -> Option<String> {
    let store = Store::open(path).ok()?;
    if let Some(r) = store
        .review_rows(None)
        .ok()?
        .into_iter()
        .find(|r| r.id == id)
    {
        return Some(r.repository);
    }
    store
        .merge_rows(None)
        .ok()?
        .into_iter()
        .find(|m| m.id == id)
        .map(|m| m.repository)
}

/// The landing a review row still has in line - the row's business now, and the reason an
/// `approved` review holds its branch. `None` when no merge row born from it is in a state the
/// queue or a person can still move, which is a row that is approved and landing NOTHING.
pub fn landing_in_line<'a>(merges: &'a [MergeRow], review_id: &str) -> Option<&'a MergeRow> {
    merges
        .iter()
        .filter(|m| m.review_id == review_id && m.state.is_open())
        .max_by_key(|m| m.created_ms)
}

/// The newest landing born from a review row, in line or not: what the row's approval DID, which is
/// what a status line says when nothing is landing it any more.
pub fn newest_landing<'a>(merges: &'a [MergeRow], review_id: &str) -> Option<&'a MergeRow> {
    merges
        .iter()
        .filter(|m| m.review_id == review_id)
        .max_by_key(|m| m.created_ms)
}

/// An `approved` review row that nothing is landing and that did NOT land: the state that reads
/// *waiting to land* with nothing doing it. It is a person's to clear
/// (`mergequeue::verbs::withdraw_by`), and one a status must print, or nobody can see it.
///
/// `approved` is terminal for the review queue: a row keeps it forever as the record of the
/// verdict, and `serve::landed` touches only the landing. So the landing's ending is the whole
/// test: a last landing of `landed` (or `landed_local`, parked for a person to push) is a finished
/// success, not a row to report forever.
pub fn stranded(r: &ReviewRow, merges: &[MergeRow]) -> bool {
    if r.state != letibot_tokencore::store::ReviewState::Approved
        || landing_in_line(merges, &r.id).is_some()
    {
        return false;
    }
    matches!(
        newest_landing(merges, &r.id).map(|m| m.state),
        Some(
            letibot_tokencore::store::MergeState::Withdrawn
                | letibot_tokencore::store::MergeState::Failed
                | letibot_tokencore::store::MergeState::TimedOut
                | letibot_tokencore::store::MergeState::Conflict
        )
    )
}

pub fn root_session(store: &Store, session: &str) -> String {
    let mut cur = session.to_string();
    for _ in 0..32 {
        let parent = store.session_parent(&cur).ok().flatten().flatten();
        match parent {
            Some(p) if !p.is_empty() => cur = p,
            _ => break,
        }
    }
    cur
}

fn job_name(what: &str, about: &str, id: &str) -> String {
    let about = if about.trim().is_empty() { id } else { about };
    letibot_tools::exec::job_name(&format!("{what}-{}", about.trim()))
        .unwrap_or_else(|| what.to_string())
}

/// The daemon's name for a review run - the board row's words and the log's.
pub fn review_job_name(r: &ReviewRow) -> String {
    job_name("review", &r.branch, &r.id)
}

/// The daemon's name for a landing's gate run.
pub fn gate_job_name(m: &MergeRow) -> String {
    job_name("gate", &m.branch, &m.id)
}

// ===== A store error is weather, not the end =====

/// The first wait after a store error, doubled per consecutive failure up to [`STORE_RETRY_CAP`].
pub const STORE_RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(1);
/// The longest wait between two attempts.
pub const STORE_RETRY_CAP: std::time::Duration = std::time::Duration::from_secs(60);

/// A run of store errors: counted, said on the hubs once per reason, and ended out loud.
#[derive(Default)]
pub(crate) struct StoreTrouble {
    failures: u32,
    said: Option<String>,
}

impl StoreTrouble {
    pub(crate) fn failed(
        &mut self,
        doing: &str,
        e: &StoreError,
        door: &dyn serve::QueueDoor,
    ) -> std::time::Duration {
        self.failures = self.failures.saturating_add(1);
        let wait = store_retry_wait(self.failures);
        let why = e.to_string();
        eprintln!(
            "  merge queue: {doing} failed ({why}) — attempt {} failed, trying again in {}s",
            self.failures,
            wait.as_secs()
        );
        if self.said.as_deref() != Some(why.as_str()) {
            door.announce(SessionEvent::warning(
                "merge_queue_store_error",
                format!(
                    "the queues could not read or write their store while {doing}: {why}. Nothing \
                     moved; they keep trying (the wait doubles up to {}s) and say so when they are \
                     serving again.",
                    STORE_RETRY_CAP.as_secs()
                ),
            ));
            self.said = Some(why);
        }
        wait
    }

    pub(crate) fn passed(&mut self, door: &dyn serve::QueueDoor) {
        if self.said.take().is_some() {
            door.announce(SessionEvent::warning(
                "merge_queue_recovered",
                format!(
                    "the queues are serving again, after {} failed attempt(s) to reach their store.",
                    self.failures
                ),
            ));
        }
        self.failures = 0;
    }
}

pub(crate) fn store_retry_wait(failures: u32) -> std::time::Duration {
    let mut wait = STORE_RETRY_FIRST;
    for _ in 1..failures {
        wait = (wait * 2).min(STORE_RETRY_CAP);
    }
    wait
}

pub(crate) fn sleep_unless_stopped(wait: std::time::Duration, stop: &AtomicBool) {
    let until = std::time::Instant::now() + wait;
    while !stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        std::thread::sleep(left.min(std::time::Duration::from_millis(250)));
    }
}

// ===== The snapshot a head's pane draws =====

/// How many moves the snapshot carries.
pub const RECENT_MOVES: usize = 60;

/// How many of a live row's OWN moves the snapshot guarantees, whatever other rows have done
/// since: the pane reads one row's history out of a window the whole queue shares, so a busy queue
/// would otherwise push a waiting row's own moves out of it.
pub const RECENT_MOVES_PER_ROW: usize = 4;

/// Both queues as the wire carries them: every row, the leases, the targets' health and the last
/// moves. A table that could not be read is named in `unreadable` and never becomes an empty
/// list.
pub fn snapshot(store: &Store) -> letibot_sessionlog::event::QueueSnapshot {
    use letibot_sessionlog::event as w;
    let mut out = w::QueueSnapshot {
        at_ms: gate::now_ms(),
        ..Default::default()
    };
    let mut unread: Vec<String> = Vec::new();
    // The gate each repository is running, as its worker published it: the machine it is on and
    // when the RUN started are facts only that row has, and they are what a head needs to show a
    // gate at all.
    let now = gate::now_ms();
    let running: std::collections::HashMap<String, letibot_tokencore::store::LiveGate> = store
        .live_gates()
        .unwrap_or_default()
        .into_iter()
        .map(|g| (g.repository.clone(), g))
        .collect();
    let lease_of: std::collections::HashMap<String, letibot_tokencore::store::QueueLease> = store
        .queue_leases()
        .unwrap_or_default()
        .into_iter()
        .map(|l| (l.repository.clone(), l))
        .collect();
    let wire_published = |repo: &str| -> Option<letibot_sessionlog::event::QueueRunningGate> {
        let live = running.get(repo)?;
        let dead = lease::gate_gone(live, lease_of.get(repo), now).is_some();
        Some(wire_live_gate(live, dead))
    };
    // The rows still in a queue, so the moves below can keep each one's own - collected where the
    // rows are read, because that is the only place their states are known as states.
    let mut live: Vec<(&'static str, String)> = Vec::new();
    match store.review_rows(None) {
        Ok(rows) => {
            for r in &rows {
                if r.state.is_open() || r.state == letibot_tokencore::store::ReviewState::Approved {
                    live.push(("review", r.id.clone()));
                }
            }
            out.reviews = rows
                .into_iter()
                .map(|r| w::QueueReview {
                    id: r.id,
                    repository: r.repository,
                    target: r.target,
                    kind: r.kind.as_str().into(),
                    session_id: r.session_id,
                    branch: r.branch,
                    state: r.state.as_str().into(),
                    owner: r.owner,
                    reviewer: r.reviewer,
                    head_sha: r.head_sha,
                    reviewed_sha: r.reviewed_sha,
                    verdict: r.verdict,
                    verdict_by: r.verdict_by,
                    attempts: r.attempts,
                    failure: r.failure,
                    reasons: r.reasons,
                    evidence: r.evidence,
                    deadline_ms: r.deadline_ms,
                    fixes: r.fixes,
                    created_ms: r.created_ms,
                    state_ms: r.state_ms,
                    brief: r.brief,
                })
                .collect()
        }
        Err(e) => unread.push(format!("the review queue: {e}")),
    }
    match store.merge_rows(None) {
        Ok(rows) => {
            for m in &rows {
                if m.state.is_open() {
                    live.push(("merge", m.id.clone()));
                }
            }
            out.merges = rows
                .into_iter()
                .map(|m| w::QueueMerge {
                    id: m.id,
                    review_id: m.review_id,
                    repository: m.repository.clone(),
                    target: m.target,
                    branch: m.branch,
                    state: m.state.as_str().into(),
                    owner: m.owner,
                    approved_sha: m.approved_sha,
                    approved_by: m.approved_by,
                    rebased_sha: m.rebased_sha,
                    landed_sha: m.landed_sha,
                    pushed: m.pushed,
                    evidence: m.evidence,
                    gate_steps: m.gate_steps.iter().map(wire_gate_step).collect(),
                    fixes: m.fixes,
                    // The step its gate is running, while it is running it: the pane's answer to
                    // *is it stuck?* without opening a file on this box (see `gate::running`).
                    running_gate: (m.state == letibot_tokencore::store::MergeState::Gating)
                        .then(|| {
                            gate::running(&m.repository)
                                .map(|g| wire_running_gate(g, running.get(&m.repository)))
                                .or_else(|| wire_published(&m.repository))
                        })
                        .flatten(),
                    created_ms: m.created_ms,
                    state_ms: m.state_ms,
                })
                .collect()
        }
        Err(e) => unread.push(format!("the merge queue: {e}")),
    }
    match store.queue_leases() {
        Ok(ls) => {
            out.leases = ls
                .into_iter()
                .map(|l| w::QueueLeaseView {
                    repository: l.repository,
                    owner: l.owner,
                    pid: l.pid,
                    host: l.host,
                    build: l.build,
                    heartbeat_ms: l.heartbeat_ms,
                    acquired_ms: l.acquired_ms,
                })
                .collect()
        }
        Err(e) => unread.push(format!("the leases: {e}")),
    }
    match store.target_healths() {
        Ok(hs) => {
            // A repository that declares no `Merge gate` is not a queue target, so its row is
            // neither a count nor an alarm: it is named once in `not_queued` instead, where the
            // pane draws one muted line. The store keeps every row; nothing here deletes one.
            let mut not_queued: Vec<String> = Vec::new();
            for h in hs {
                if setup::not_a_queue_target(&h) {
                    if !not_queued.contains(&h.repository) {
                        not_queued.push(h.repository.clone());
                    }
                    continue;
                }
                out.targets.push(w::TargetHealthView {
                    repository: h.repository.clone(),
                    target: h.target,
                    sha: h.sha,
                    state: h.state.as_str().into(),
                    checked_ms: h.checked_ms,
                    evidence: h.evidence,
                    gate_steps: h.gate_steps.iter().map(wire_gate_step).collect(),
                    // A `gating` target's step, read the same way: a `queued` merge row is
                    // waiting on exactly this, and *which step, and how long* is the answer to
                    // *why is nothing landing?*
                    running_gate: (h.state == letibot_tokencore::store::HealthState::Gating)
                        .then(|| {
                            gate::running(&h.repository)
                                .map(|g| wire_running_gate(g, running.get(&h.repository)))
                                .or_else(|| wire_published(&h.repository))
                        })
                        .flatten(),
                });
            }
            not_queued.sort();
            out.not_queued = not_queued;
        }
        Err(e) => unread.push(format!("the targets' health: {e}")),
    }
    match store.recent_transitions(RECENT_MOVES) {
        Ok(ts) => {
            // Each live row's own last moves as well, so a row's history survives a window that
            // other rows filled: the union is by `seq`, so a move already in the window is not said
            // twice, and the reading stays in order - which is what a from-to chain needs.
            let mut moves = ts;
            let mut have: std::collections::HashSet<i64> = moves.iter().map(|t| t.seq).collect();
            for (queue, id) in &live {
                let Ok(history) = store.transitions(queue, id) else {
                    continue;
                };
                for t in history.iter().rev().take(RECENT_MOVES_PER_ROW) {
                    if have.insert(t.seq) {
                        moves.push(t.clone());
                    }
                }
            }
            moves.sort_by_key(|t| t.seq);
            out.recent = moves
                .into_iter()
                .map(|t| w::QueueMove {
                    queue: t.queue,
                    entry_id: t.entry_id,
                    repository: t.repository,
                    from: t.from_state,
                    to: t.to_state,
                    at_ms: t.at_ms,
                    by: t.by,
                    why: t.why,
                })
                .collect()
        }
        Err(e) => unread.push(format!("the history: {e}")),
    }
    match store.archived_v23_queue() {
        Ok(a) => out.archived = a.len(),
        Err(e) => unread.push(format!("the v23 archive: {e}")),
    }
    if !unread.is_empty() {
        out.unreadable = Some(format!(
            "could not be read, so the pane is NOT showing it (empty here means unread, not \
             empty): {}",
            unread.join("; ")
        ));
    }
    out
}

/// One running step, as the wire spells it - and the run it belongs to: the machine it is on and
/// when the RUN started. A gate whose machine and age a head cannot see is a gate nobody can tell
/// from a stuck one, which is how one ran for four days unseen.
pub fn wire_running_gate(
    g: gate::RunningGate,
    live: Option<&letibot_tokencore::store::LiveGate>,
) -> letibot_sessionlog::event::QueueRunningGate {
    letibot_sessionlog::event::QueueRunningGate {
        command: g.command,
        step: g.step,
        of: g.of,
        started_ms: g.started_ms,
        tail: g.tail,
        log_bytes: g.log_bytes,
        host: live.map(|l| l.host.clone()).unwrap_or_default(),
        run_ms: live.map(|l| l.started_ms).unwrap_or(0),
        died: false,
    }
}

/// A gate_live row no daemon is driving, as the wire carries it: where it died, not that it runs.
pub fn wire_live_gate(
    live: &letibot_tokencore::store::LiveGate,
    died: bool,
) -> letibot_sessionlog::event::QueueRunningGate {
    letibot_sessionlog::event::QueueRunningGate {
        command: live.command.clone(),
        step: live.step,
        of: live.of_step,
        started_ms: live.step_ms,
        tail: String::new(),
        log_bytes: 0,
        host: live.host.clone(),
        run_ms: live.started_ms,
        died,
    }
}

/// One gate step, as the wire spells it.
pub fn wire_gate_step(
    s: &letibot_tokencore::store::MergeGateStep,
) -> letibot_sessionlog::event::MergeGateStep {
    use letibot_sessionlog::event::MergeGateOutcome as W;
    use letibot_tokencore::store::MergeGateOutcome as S;
    letibot_sessionlog::event::MergeGateStep {
        command: s.command.clone(),
        outcome: match s.outcome {
            S::Passed => W::Passed,
            S::Failed => W::Failed,
            S::NotRun => W::NotRun,
            S::NoGate => W::NoGate,
            S::TimedOut => W::TimedOut,
            S::Killed => W::Killed,
        },
        output: s.output.clone(),
        started_ms: s.started_ms,
        elapsed_ms: s.elapsed_ms,
    }
}

// ===== The production door, and the startup =====

/// The daemon's door: every hub for announcements, the bell for the review queue's session and a
/// project's main session.
pub struct RegistryDoor {
    pub registry: Arc<letibot_sessionlog::registry::Registry>,
    pub store_path: std::path::PathBuf,
}

/// Whether a session is live in this daemon now: held, or spawned and not yet opened
/// (`Registry::opening`). A spawned child gets its handle before its own thread has opened the
/// session, and a reviewer's open is a clone and a VM boot, so "held" alone answers no too early.
pub fn session_is_live(
    registry: &letibot_sessionlog::registry::Registry,
    session_id: &str,
) -> bool {
    registry.get(session_id).is_some() || registry.opening(session_id)
}

/// Whether `owner` names `session`: its id exactly, or its `/rename` title under the store's name
/// rule ([`letibot_tokencore::store::same_name`]). A blank owner names nobody.
pub fn owner_names(session: &str, owner: &str, title: Option<&str>) -> bool {
    let owner = owner.trim();
    if owner.is_empty() {
        return false;
    }
    session == owner || title.is_some_and(|t| letibot_tokencore::store::same_name(t, owner))
}

/// The `/rename` title the store or the live registry holds for `session`.
pub fn session_title(
    store: Option<&Store>,
    registry: Option<&letibot_sessionlog::registry::Registry>,
    session: &str,
) -> Option<String> {
    store
        .and_then(|s| s.title(session).ok().flatten())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            registry
                .and_then(|r| r.title_of(session))
                .filter(|t| !t.trim().is_empty())
        })
}

/// The `[queue] owner` of `repository`'s project, or `None` when it names none.
pub fn owner_of(repository: &str) -> Option<String> {
    settings::for_repository(Path::new(repository))
        .ok()
        .and_then(|s| s.owner)
}

/// Whether `session` is a top-level session: a subagent is addressed by id, never by a name.
fn top_level(
    store: Option<&Store>,
    registry: Option<&letibot_sessionlog::registry::Registry>,
    session: &str,
) -> bool {
    let live = registry
        .and_then(|r| r.parent_of(session))
        .is_some_and(|p| !p.is_empty());
    let stored = store
        .and_then(|s| s.session_parent(session).ok().flatten().flatten())
        .is_some_and(|p| !p.is_empty());
    !live && !stored
}

/// The workspace the store or the live registry holds for `session`.
fn session_workspace(
    store: Option<&Store>,
    registry: Option<&letibot_sessionlog::registry::Registry>,
    session: &str,
) -> Option<PathBuf> {
    store
        .and_then(|s| s.session_workspace(session).ok().flatten())
        .filter(|w| !w.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let w = registry?.wiring(session).workspace;
            (!w.trim().is_empty()).then(|| PathBuf::from(w))
        })
}

/// Whether `session` is the `[queue] owner` of a repository its workspace is a session of.
pub fn owns_a_queue(
    store: Option<&Store>,
    registry: Option<&letibot_sessionlog::registry::Registry>,
    session: &str,
) -> bool {
    if !top_level(store, registry, session) {
        return false;
    }
    let title = session_title(store, registry, session);
    session_workspace(store, registry, session).is_some_and(|w| {
        repositories_of_workspace_cached(&w)
            .into_iter()
            .any(|repo| {
                owner_of(&repo).is_some_and(|owner| owner_names(session, &owner, title.as_deref()))
            })
    })
}

/// The held sessions that are `repository`'s `[queue] owner` - the only ones its queue news
/// reaches. Empty when the project names no owner.
fn owner_sessions(
    registry: &letibot_sessionlog::registry::Registry,
    store: Option<&Store>,
    repository: &str,
) -> Vec<String> {
    let Some(owner) = owner_of(repository) else {
        return Vec::new();
    };
    registry
        .held_ids()
        .into_iter()
        .filter(|id| !letibot_sessionlog::is_gatekeeper_session(id))
        .filter(|id| top_level(store, Some(registry), id))
        .filter(|id| {
            let title = session_title(store, Some(registry), id);
            owner_names(id, &owner, title.as_deref())
        })
        .filter(|id| {
            session_workspace(store, Some(registry), id).is_some_and(|w| {
                repositories_of_workspace(&w)
                    .iter()
                    .any(|r| r == repository)
                    || git::repository_key(&w).as_deref() == Some(repository)
            })
        })
        .collect()
}

/// Publish `event` on the hubs of `repository`'s `[queue] owner` only: no other session of the
/// daemon is told a queue that is not hers. Answers how many hubs it reached.
pub fn publish_to_owner(
    registry: &letibot_sessionlog::registry::Registry,
    store_path: Option<&Path>,
    repository: &str,
    event: SessionEvent,
) -> usize {
    let store = store_path.and_then(|p| Store::open(p).ok());
    let mut reached = 0;
    for id in owner_sessions(registry, store.as_ref(), repository) {
        if let Some(hub) = registry.get(&id) {
            hub.publish(event.clone());
            reached += 1;
        }
    }
    reached
}

impl serve::QueueDoor for RegistryDoor {
    fn announce(&self, event: SessionEvent) {
        if !matches!(&event, SessionEvent::Warning { .. }) {
            self.registry.broadcast(event);
            return;
        }
        // A warning is a queue error or a gate's alarm: it reaches the owners of the queues this
        // daemon serves, and no other session's transcript is given it.
        let store = Store::open(&self.store_path).ok();
        for id in self.registry.held_ids() {
            if !owns_a_queue(store.as_ref(), Some(&self.registry), &id) {
                continue;
            }
            if let Some(hub) = self.registry.get(&id) {
                hub.publish(event.clone());
            }
        }
    }

    fn announce_to(&self, repository: &str, event: SessionEvent) {
        publish_to_owner(&self.registry, Some(&self.store_path), repository, event);
    }

    /// The box's own answer, through the door's usage endpoint - the same read a session makes when
    /// it restarts onto a park ([`crate::harness::usage::the_door_has_room`]), and the same
    /// daemon-wide poll, so asking often costs one request per door per period.
    fn limit_has_room(&self, model: &str) -> bool {
        crate::harness::usage::the_door_has_room(model)
    }

    fn ring_reviewers(&self) {
        // The review queue's session this daemon holds, found by shape
        // ([`letibot_sessionlog::is_gatekeeper_session`]) because each workspace has its own id.
        // Holding none (not opened yet) rings nobody; `Sessions::serve_reviews` serves the row.
        if self.registry.bell().is_closed() {
            return;
        }
        let Some(host) = self
            .registry
            .held_ids()
            .into_iter()
            .find(|id| letibot_sessionlog::is_gatekeeper_session(id))
        else {
            return;
        };
        self.registry.bell().ring_wake(&host);
    }

    fn ring_project(&self, session_id: &str) -> Result<String, String> {
        let store = Store::open(&self.store_path).map_err(|e| e.to_string())?;
        let host = root_session(&store, session_id);
        if host.is_empty() {
            return Err("the row names no session".into());
        }
        if !owns_a_queue(Some(&store), Some(&self.registry), &host) {
            return Err(format!(
                "`{host}` is not the `[queue] owner` of its project, so it is not rung for the \
                 queue"
            ));
        }
        if self.registry.get(&host).is_none() {
            match self.registry.resumable(&host) {
                Some(brief) => {
                    self.registry
                        .create(&host, &brief.title, brief.wiring)
                        .map_err(|e| format!("`{host}` could not be resumed: {e}"))?;
                }
                None => {
                    return Err(format!(
                        "the project session `{host}` is in neither this daemon nor the store"
                    ));
                }
            }
        }
        if self.registry.bell().is_closed() {
            return Err("the daemon is shutting down".into());
        }
        self.registry.bell().ring_wake(&host);
        Ok(format!("the project session `{host}` was rung"))
    }

    fn session_live(&self, session_id: &str) -> bool {
        session_is_live(&self.registry, session_id)
    }

    fn repository_roots(&self, repository: &str) -> Vec<String> {
        match Store::open(&self.store_path) {
            Ok(store) => self.roots_of(&store, repository),
            Err(_) => Vec::new(),
        }
    }

    fn sees_sessions(&self) -> bool {
        true
    }

    fn ring_repository(&self, repository: &str) -> Result<String, String> {
        let store = Store::open(&self.store_path).map_err(|e| e.to_string())?;
        if self.registry.bell().is_closed() {
            return Err("the daemon is shutting down".into());
        }
        let roots = self.roots_of(&store, repository);
        if roots.is_empty() {
            return Err(format!(
                "no root session of {repository} is open in this daemon; the next one that wakes \
                 there reads it"
            ));
        }
        for r in &roots {
            self.registry.bell().ring_wake(r);
        }
        Ok(format!("rang {}", roots.join(", ")))
    }

    /// The same recipients, told in words: [`ring_repository`] only wakes them, and a red target
    /// has a sentence a person needs and a session must act on. It answers with who was told and
    /// who was not, because "told nobody" must not be claimable.
    fn delivers(&self) -> bool {
        true
    }

    fn deliver_repository(&self, repository: &str, text: &str) -> Result<String, String> {
        let store = Store::open(&self.store_path).map_err(|e| e.to_string())?;
        let roots = self.roots_of(&store, repository);
        if roots.is_empty() {
            return Err(format!(
                "no root session of {repository} is open in this daemon, so nothing would read a \
                 message about it"
            ));
        }
        let mut told: Vec<String> = Vec::new();
        let mut missed: Vec<String> = Vec::new();
        for r in &roots {
            match self.deliver(r, text) {
                Ok(_) => told.push(r.clone()),
                Err(e) => missed.push(format!("`{r}`: {e}")),
            }
        }
        if told.is_empty() {
            return Err(missed.join("; "));
        }
        Ok(format!("told {}", told.join(", ")))
    }

    /// One session and no other: the queue's verdict on the gate it asked for. The message is the
    /// one a head reads (`CommandKind::Message`), and its wake is the same one a job's end rings,
    /// so an idle session starts a turn and a busy one reads it at its next boundary.
    fn deliver_session(&self, session_id: &str, text: &str) -> Result<String, String> {
        self.deliver(session_id, text)
    }

    /// The package that owns a branch, read from the store: the session that put the row up, the
    /// owner directory of its worktree, or the session its `pk/<sid8>/<name>` branch names
    /// (`mergequeue::package::owner_of_row`).
    fn owning_package(
        &self,
        branch: &str,
        session_id: &str,
        worktree: Option<&str>,
    ) -> Option<String> {
        let store = Store::open(&self.store_path).ok()?;
        package::owner_of_row(&store, branch, session_id, worktree)
    }

    /// A package session that ended but is in the store comes back for the queue's message: the
    /// same create and ring a rung project session gets, so the message reaches a turn that starts.
    fn reopen_session(&self, session_id: &str) -> Result<(), String> {
        if self.registry.get(session_id).is_some() || self.registry.opening(session_id) {
            return Ok(());
        }
        let Some(brief) = self.registry.resumable(session_id) else {
            return Err(format!(
                "`{session_id}` is in neither this daemon nor the store, so it cannot be reopened"
            ));
        };
        self.registry
            .create(session_id, &brief.title, brief.wiring)
            .map_err(|e| format!("`{session_id}` could not be reopened: {e}"))?;
        if !self.registry.bell().is_closed() {
            self.registry.bell().ring_wake(session_id);
        }
        Ok(())
    }
}

impl RegistryDoor {
    /// A message on one session's own queue, from the queue: `deliver_repository`'s unit.
    /// `Hub::submit` does not refuse a command on a closed hub (it queues it where nothing will
    /// drain it), so `wake_its_own_reader` is the only liveness answer this door has.
    fn deliver(&self, session_id: &str, text: &str) -> Result<String, String> {
        let Some(hub) = self.registry.get(session_id) else {
            return Err(format!(
                "no session `{session_id}` is live in this daemon, so nothing would read a message \
                 to it"
            ));
        };
        let from = self
            .registry
            .held_ids()
            .into_iter()
            .find(|id| letibot_sessionlog::is_gatekeeper_session(id))
            .unwrap_or_else(|| "the merge queue".to_string());
        let frame = hub.submit(
            letibot_sessionlog::hub::DAEMON_SUBMITTER,
            format!(
                "queue-notice-{}",
                letibot_sessionlog::registry::short_id(session_id)
            ),
            0,
            letibot_sessionlog::CommandKind::Message {
                from,
                text: text.to_string(),
                intent: None,
            },
        );
        match &frame {
            letibot_sessionlog::ServerFrame::Accepted { .. } => {
                if !hub.wake_its_own_reader() {
                    return Err(format!(
                        "`{session_id}`'s session went away as the message reached it: its hub is \
                         closed, so no turn will be started for it"
                    ));
                }
                Ok(format!("`{session_id}` was told"))
            }
            other => Err(format!("`{session_id}` refused the message: {other:?}")),
        }
    }
    /// The root sessions this daemon holds whose workspace is `repository`: not the review queue's
    /// own session, not a subagent (its root is the one that hears), and nobody but the
    /// repository's `[queue] owner`.
    fn roots_of(&self, store: &Store, repository: &str) -> Vec<String> {
        let Some(owner) = owner_of(repository) else {
            return Vec::new();
        };
        self.registry
            .held_ids()
            .into_iter()
            .filter(|id| !letibot_sessionlog::is_gatekeeper_session(id))
            .filter(|id| self.registry.parent_of(id).is_none())
            .filter(|id| !matches!(store.session_parent(id), Ok(Some(Some(p))) if !p.is_empty()))
            .filter(|id| {
                session_workspace(Some(store), Some(&self.registry), id).is_some_and(|w| {
                    repositories_of_workspace(&w)
                        .iter()
                        .any(|r| r == repository)
                })
            })
            .filter(|id| {
                let title = session_title(Some(store), Some(&self.registry), id);
                owner_names(id, &owner, title.as_deref())
            })
            .collect()
    }
}

/// What the daemon's log says its queues will serve, read from the SAME list the
/// supervisor's pass reads ([`assigned_repositories`]), so the line and the work cannot
/// disagree.
pub fn serving_line(workspace: &Path) -> String {
    let settings = settings::for_repository(workspace).unwrap_or_default();
    let repos = assigned_repositories(workspace, &settings);
    let names = |rs: &[String]| {
        rs.iter()
            .map(|r| {
                Path::new(r)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| r.clone())
            })
            .collect::<Vec<_>>()
    };
    match repos.as_slice() {
        [] if git::repo_root(workspace).is_err() => format!(
            "  queues: serves no queue (the folder is not a repository) — {} is assigned no \
             repository; set `[queue] serve` in leticode.toml to assign one, so no lease is \
             claimed here",
            workspace.display()
        ),
        [] => format!(
            "  queues: serves no queue (no repository is assigned to this daemon) — set \
             `[queue] serve` in leticode.toml to assign one at {}",
            workspace.display()
        ),
        [one] => {
            format!("  queues: serving the repository {one} when this daemon can take its lease")
        }
        many => format!(
            "  queues: serving the {} repositories assigned to this daemon, when it can take \
             each one's lease: {}",
            many.len(),
            names(many).join(", ")
        ),
    }
}

/// Start the queues for a daemon: `None` with no `--store` (the queues live in the store)
/// and `None` under `--no-queue`.
pub fn spawn_for(
    cfg: &crate::config::Config,
    stop: Arc<AtomicBool>,
    registry: Arc<letibot_sessionlog::registry::Registry>,
    desk: Arc<letibot_tools::builtins::verdict::ReviewDesk>,
    claude: Arc<review::claude::Runs>,
) -> Option<JoinHandle<()>> {
    // The queue's tables are the shared file's, and the door below reads nothing else.
    let store_path = cfg.store_at()?.path("merge_queue");
    let env = serve::QueueEnv::production(
        Arc::new(RegistryDoor {
            registry: registry.clone(),
            store_path: store_path.clone(),
        }),
        cfg.landing_root.clone(),
        desk,
        // The one pool of machines, shared with the review pool - the per-host cap is a fact
        // about this daemon's work, so the queue's workers and the reviewers count against the same
        // four places on a host.
        cfg.review_hosts.clone(),
        cfg.reviewers_at_once,
        cfg.reviewer_hosts.clone(),
        claude,
    );
    // Every daemon hears every repository's moves: the worker below announces only what THIS
    // daemon moves, so a head attached here would never re-read a queue another daemon serves.
    // The watcher reads the shared store's history and says the rest.
    {
        let registry = registry.clone();
        if let Err(e) = watch::spawn(
            store_path.clone(),
            lease::this_daemon().owner.clone(),
            Arc::new(move |e| {
                registry.broadcast(e);
            }),
            stop.clone(),
        ) {
            eprintln!("  queues: other daemons' moves will not be heard here: {e}");
        }
    }
    // Where a gate builds and how much room it needs: read once here, so every gate of this
    // daemon reads one `[queue]` table rather than the file again per run.
    gate_cache::set(Some(cfg.gate_cache.clone()));
    if !cfg.serve_queues {
        // The line the daemon's log carries, which is where an operator asks why nothing lands
        // from this daemon: the cause, why it exists, and what still works here. Two causes -
        // the flag, and a one-shot, which implies it.
        if cfg.one_shot {
            eprintln!(
                "  queues: this daemon serves NO queue (a one-shot run) — it runs its steps and \
                 exits, so a lease it claimed here would outlive it as a lease whose holder is \
                 already dead; nothing is claimed, gated or landed, and other daemons' moves are \
                 still relayed to its heads"
            );
            return None;
        }
        eprintln!(
            "  queues: this daemon serves NO queue (--no-queue) — it neither claims a merge-queue \
             lease nor gates a target nor lands a branch, so a package worker cannot be set to \
             fixing a `main` nobody asked it about; other daemons' moves are still relayed to its \
             heads"
        );
        return None;
    }
    // The disk this daemon's gates build on, before anything is claimed: stale gate caches go
    // back now rather than when a gate is already out of room. One pass per start, on stderr.
    gate_cache::gc_now(&gate_cache::roots(), cfg.gate_cache.days);
    let service = serve::QueueService::new(store_path, &cfg.workspace, env);
    match service.spawn(stop) {
        Ok(h) => {
            // The line is [`serving_line`]'s, which is the supervisor's own list: the claim and
            // the work are one reading of one rule.
            eprintln!("{}", serving_line(&cfg.workspace));
            Some(h)
        }
        Err(e) => {
            eprintln!("  queues: not served — the thread did not start: {e}");
            None
        }
    }
}

/// Why this daemon's queues still need it, if they do: the merge queue's half of the idle
/// exit. A repository whose lease this daemon holds and that has a row in line (queued or
/// gating waiting or under review) is work it is serving.
pub fn busy_here(store_path: &Path) -> Option<String> {
    use letibot_tokencore::store::{MergeState, ReviewState};
    let store = Store::open(store_path).ok()?;
    let me = &lease::this_daemon().owner;
    for l in store.queue_leases().ok()? {
        if &l.owner != me {
            continue;
        }
        let key = l.repository.as_str();
        let landing = store
            .merge_rows(Some(key))
            .ok()?
            .into_iter()
            .any(|m| matches!(m.state, MergeState::Queued | MergeState::Gating));
        let reviewing = store
            .review_rows(Some(key))
            .ok()?
            .into_iter()
            .any(|r| matches!(r.state, ReviewState::Waiting | ReviewState::Reviewing));
        if landing || reviewing {
            return Some(format!("the merge queue of {key} has work in line"));
        }
    }
    None
}

/// The repository a workspace is a session OF - the queues' key, the canonical main checkout
/// the checkout the workspace is in (a worktree counts as its repository), a same-named child, or
/// its only repository child. `None` for a directory that merely CONTAINS repositories.
pub fn repository_of_workspace(workspace: &Path) -> Option<String> {
    repo_of_workspace(workspace).and_then(|r| git::repository_key(&r))
}

/// Every repository a workspace is a session of, as the queues key them: the one
/// [`repository_of_workspace`] names, or each repository of a folder that is one project of
/// several (`git::repos_of_workspace`: children sharing an `origin` owner).
pub fn repositories_of_workspace(workspace: &Path) -> Vec<String> {
    git::repos_of_workspace(workspace)
        .iter()
        .filter_map(|r| git::repository_key(r))
        .collect()
}

/// Resolve a `[queue] serve` entry: absolute as written, `~` against home, else against
/// the daemon's workspace.
fn serve_path(workspace: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    let raw = p.to_string_lossy();
    if (raw == "~" || raw.starts_with("~/"))
        && let Some(home) = crate::leticode_config::workspace::home_dir()
    {
        return home.join(raw.trim_start_matches('~').trim_start_matches('/'));
    }
    workspace.join(p)
}

/// The repositories a daemon at `workspace` is ASSIGNED to serve: every path of `[queue] serve`
/// that is a checkout, plus every repository the workspace is a session of when
/// `[queue] serve_subrepos` is set. Nothing is served without an assignment.
pub fn assigned_repositories(workspace: &Path, settings: &settings::QueueSettings) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |key: String| {
        if !out.contains(&key) {
            out.push(key);
        }
    };
    for p in &settings.serve {
        let path = serve_path(workspace, p);
        if let Some(key) = git::repo_of_worktree(&path).map(|r| r.display().to_string()) {
            add(key);
        }
    }
    if settings.serve_subrepos {
        for key in repositories_of_workspace(workspace) {
            add(key);
        }
    }
    out
}

/// Whether `[queue] mute` names this repository: by its directory name or by its key.
pub fn is_muted(key: &str, mute: &[String]) -> bool {
    let dir = Path::new(key).file_name().and_then(|n| n.to_str());
    mute.iter().any(|m| m == key || Some(m.as_str()) == dir)
}

/// The names in `mute` that match none of `keys`.
pub fn unknown_mutes<'a>(keys: &[String], mute: &'a [String]) -> Vec<&'a str> {
    mute.iter()
        .filter(|m| !keys.iter().any(|k| is_muted(k, std::slice::from_ref(m))))
        .map(String::as_str)
        .collect()
}

/// [`repository_of_workspace`], remembered for a minute: a head asks for the queues on every move
/// and each answer names the asking session's repository, which does not change between two
/// moves - so git need not be asked each time.
pub fn repository_of_workspace_cached(workspace: &Path) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    type Memo = Mutex<HashMap<std::path::PathBuf, (Instant, Option<String>)>>;
    static MEMO: OnceLock<Memo> = OnceLock::new();
    const KEEP: Duration = Duration::from_secs(60);
    let memo = MEMO.get_or_init(Default::default);
    if let Some((at, r)) = memo
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(workspace)
        && at.elapsed() < KEEP
    {
        return r.clone();
    }
    let r = repository_of_workspace(workspace);
    memo.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(workspace.to_path_buf(), (Instant::now(), r.clone()));
    r
}

/// [`repositories_of_workspace`], remembered for a minute - see the single form above.
pub fn repositories_of_workspace_cached(workspace: &Path) -> Vec<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    type Memo = Mutex<HashMap<std::path::PathBuf, (Instant, Vec<String>)>>;
    static MEMO: OnceLock<Memo> = OnceLock::new();
    const KEEP: Duration = Duration::from_secs(60);
    let memo = MEMO.get_or_init(Default::default);
    if let Some((at, r)) = memo
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(workspace)
        && at.elapsed() < KEEP
    {
        return r.clone();
    }
    let r = repositories_of_workspace(workspace);
    memo.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(workspace.to_path_buf(), (Instant::now(), r.clone()));
    r
}

/// Whether the daemon at `workspace` is assigned `repo` by its `[queue]` settings. A daemon
/// with no assignment serves no repository, wherever it is seated.
pub fn serves(workspace: &Path, repo: &Path) -> bool {
    let key = std::fs::canonicalize(repo).unwrap_or_else(|_| repo.to_path_buf());
    let settings = settings::for_repository(workspace).unwrap_or_default();
    assigned_repositories(workspace, &settings)
        .iter()
        .any(|mine| Path::new(mine) == key)
}

/// The hubs a repository's queue alert goes to: the sessions this registry holds whose
/// workspace is INSIDE `repository` - the checkout, a folder under it, or one of its worktrees -
/// and the review queue's own session, whose board IS the queue. Never every hub - a red `main` is
/// news to those and noise everywhere else.
///
/// Inside, not identified with: a folder that holds a repository is identified with it for
/// peering, notes and branches, but a session seated above the tree is not in it. This asks git
/// where the session stands (`repository_key` answers only inside a checkout).
pub fn hubs_of_repository(
    registry: &letibot_sessionlog::registry::Registry,
    store: Option<&Store>,
    repository: &str,
) -> Vec<String> {
    registry
        .held_ids()
        .into_iter()
        .filter(|id| {
            letibot_sessionlog::is_gatekeeper_session(id)
                || store
                    .and_then(|s| s.session_workspace(id).ok().flatten())
                    .is_some_and(|w| seated_in_repository(Path::new(&w), repository))
        })
        .collect()
}

/// Whether `workspace` stands inside the repository named by `repository` - the checkout itself, a
/// folder under it, or a worktree of it. `None` from git - not inside any checkout - is no.
fn seated_in_repository(workspace: &Path, repository: &str) -> bool {
    git::repository_key(workspace).is_some_and(|key| key == repository)
}

/// Publish `event` on [`hubs_of_repository`]'s hubs only. Answers how many it reached.
pub fn publish_for_repository(
    registry: &letibot_sessionlog::registry::Registry,
    store_path: Option<&Path>,
    repository: &str,
    event: SessionEvent,
) -> usize {
    let store = store_path.and_then(|p| Store::open(p).ok());
    let mut reached = 0;
    for id in hubs_of_repository(registry, store.as_ref(), repository) {
        if let Some(hub) = registry.get(&id) {
            hub.publish(event.clone());
            reached += 1;
        }
    }
    reached
}
