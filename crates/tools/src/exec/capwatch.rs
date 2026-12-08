//! The memory cap on a host whose kernel will not hold one.
//!
//! On cgroup v2 the cap is `memory.max` and the kernel enforces it at the instant a process
//! reaches it; nothing here runs, and nothing here needs to. On a host whose tree has no memory
//! controller — macOS's process groups, a Linux box with no delegated cgroup — `cap_memory` can
//! record a number and no kernel will act on it. That is the hole R448 is: a `bash` job on mac1-4
//! (`while :; do a.append('x'*10_000_000); done`, no `memory` argument) grew for 1h44m until macOS
//! killed the session, and the tool's own memory caps never once applied, because on that platform
//! `ScopeTree::cap_memory` returned `Err` and the job ran with `MemoryCap::NotAsked` and no
//! reader.
//!
//! So the cap is kept by a poller instead: one look a second at each watched job's scope through
//! [`ScopeTree::memory_use`], and the tree's own kill when a reading — and the one after it — are
//! past the number. A second of growth on a box with 16 GiB to spare is a far smaller price than
//! the session that died, and it is the only price available: there is no interrupt to hook.
//!
//! This module is the *keeper* of the promise, not a second policy: the number comes from
//! [`cap_to_hold`], which reads the same [`MemoryCap`] the cgroup path wrote. Where the kernel
//! holds the cap, `memory_cap_is_kernel_held` is `true`, no thread starts, and nothing in this
//! file runs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime};

use super::jobs::{Job, JobId, JobState, MemoryCap};
use super::memory::{poll_default_cap, total_ram};
use super::scope::{ScopeTree, human_bytes};

/// Who ends a job at its memory cap, as [`JobState::Killed`] says it. Rendered by
/// [`JobState::word`], so the row reads `killed by its memory cap — killed at 6.2 GiB (cap 4 GiB)`.
pub const MEMORY_CAP_KILL: &str = "its memory cap";

/// How often the watcher looks.
///
/// One second is the whole cost of the design: a job that doubles its footprint every second
/// reaches a 16 GiB cap one doubling late at worst. It is not smaller because each look walks
/// `/proc` (or every pid's `rusage`) for every watched scope, and a poller that costs the box more
/// than the work it watches is a poller somebody turns off. It is not larger because R448's job
/// grew for 1h44m: the bound has to arrive long before the box runs out.
pub const POLL_TICK: Duration = Duration::from_secs(1);

/// The cap a watched job is held to, or `None` when nothing is to hold it. Pure, so the three
/// cases are tested without a process.
///
/// * [`MemoryCap::Capped`] — the cap the host wrote. The same number the cgroup path would have
///   put in `memory.max`, which is what "the same cap the cgroup path uses" means: this reads the
///   field the cgroup path wrote, not a second opinion of its own.
/// * [`MemoryCap::NotAsked`] — no cap was asked for, which on macOS is every job (its policy has
///   no `/proc/meminfo` to size one from). The default is
///   [`poll_default_cap`]: a quarter of RAM, never more than 16 GiB. **This includes a `memory:
///   "uncapped"` the operator granted** — on a host with no kernel controller the grant lifts
///   `memory.max`, and there is no `memory.max` to lift; the alternative is a job that can take
///   the box, which is the thing the grant was never a decision about.
/// * [`MemoryCap::Uncapped`] — a cap was asked for and the TREE refused it. Deliberately not
///   watched: that is the shape a Linux box with a cgroup tree and no delegated memory controller
///   produces for every job at its 64 MiB default, and holding those by polling would kill
///   ordinary builds at 64 MiB on a box whose own cgroup already bounds the whole container. That
///   host's gap is a delegation problem, said in its own `why`, not a number for a poller to
///   enforce.
pub fn cap_to_hold(cap: &MemoryCap, poll_default: u64) -> Option<u64> {
    match cap {
        MemoryCap::Capped(bytes) => Some(*bytes),
        MemoryCap::NotAsked => Some(poll_default),
        MemoryCap::Uncapped { .. } => None,
    }
}

/// A job the watcher ended, and the two numbers that say why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapKilled {
    pub job: JobId,
    /// What the scope held at the reading that passed the cap.
    pub used: u64,
    /// The cap it was held to, from [`cap_to_hold`].
    pub cap: u64,
    pub at: SystemTime,
}

/// One job's stake in the poll.
struct Watched {
    job: Arc<Job>,
    cap: u64,
    /// Whether the last reading was past the cap. A cap is not enforced on one sample: a job that
    /// was over for a second and is back under it released memory, and a build that touches a
    /// 4 GiB index for a moment is not a runaway. Two consecutive readings are the verdict.
    over: bool,
    /// Settled by this watch and waiting to leave the list.
    done: bool,
}

/// The watcher. One per [`super::host::HostProcesses`], and on a host whose kernel holds its caps
/// it holds no thread and no list: every method is a no-op, so the cgroup path is untouched.
pub struct CapWatch {
    watching: Mutex<Vec<Watched>>,
    killed: Mutex<Vec<CapKilled>>,
    wake: Condvar,
    closed: AtomicBool,
    /// Whether this host has a poller at all — `false` on a tree whose caps the kernel holds.
    holding: bool,
    /// What `NotAsked` means here: a quarter of this box's RAM, capped.
    default_cap: u64,
}

impl CapWatch {
    /// The watcher for `tree`. The thread starts only when `holding` is set, which is the host's
    /// `!tree.memory_cap_is_kernel_held()`: on cgroup v2 with the memory controller there is
    /// nothing to poll and no thread is spawned.
    pub fn new(tree: Arc<dyn ScopeTree>, holding: bool) -> Arc<CapWatch> {
        let w = Arc::new(CapWatch {
            watching: Mutex::new(Vec::new()),
            killed: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            closed: AtomicBool::new(false),
            holding,
            default_cap: poll_default_cap(total_ram()),
        });
        if holding {
            let watch = Arc::clone(&w);
            if let Err(e) = std::thread::Builder::new()
                .name("letibot-capwatch".into())
                .spawn(move || watch.run(tree))
            {
                // Said rather than swallowed: on this platform a failed poller means a cap that
                // reads as held and is not, which is the exact silence R448 was written against.
                eprintln!(
                    "letibot: the memory cap watcher did not start ({e}); jobs run with NO \
                     memory bound on a host with no kernel memory controller"
                );
            }
        }
        w
    }

    /// Whether this host's caps are kept by the poller rather than the kernel.
    pub fn holding(&self) -> bool {
        self.holding
    }

    /// The cap a job on this host that asked for none is held to, for `describe()` and a test.
    pub fn default_cap(&self) -> u64 {
        self.default_cap
    }

    /// Watch a job. A no-op when nothing polls, and idempotent by job id.
    pub fn watch(&self, job: Arc<Job>) {
        if !self.holding || self.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(cap) = cap_to_hold(job.memory_cap(), self.default_cap) else {
            return;
        };
        let mut g = self.watching.lock().unwrap_or_else(|e| e.into_inner());
        if !g.iter().any(|w| w.job.id == job.id) {
            g.push(Watched {
                job,
                cap,
                over: false,
                done: false,
            });
        }
    }

    /// What this watcher has ended, oldest last. Taken by the host to say so once.
    pub fn killed(&self) -> Vec<CapKilled> {
        self.killed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.wake.notify_all();
    }

    fn run(&self, tree: Arc<dyn ScopeTree>) {
        loop {
            {
                let g = self.watching.lock().unwrap_or_else(|e| e.into_inner());
                if self.closed.load(Ordering::SeqCst) {
                    return;
                }
                let _ = self
                    .wake
                    .wait_timeout(g, POLL_TICK)
                    .unwrap_or_else(|e| e.into_inner());
            }
            if self.closed.load(Ordering::SeqCst) {
                return;
            }
            self.scan(tree.as_ref());
        }
    }

    /// One look at every watched job, and the ends it decided. Public, and split out from the
    /// thread for the same reason [`super::host::Deadlines::scan`] is: a test can look twice and
    /// see the second look do what the first only counted.
    ///
    /// Reads and decisions happen under the list's lock; the kill happens after it is released,
    /// because `end` waits up to five seconds for a group to empty and a spawn must not block
    /// behind somebody else's reap.
    pub fn scan(&self, tree: &dyn ScopeTree) -> Vec<CapKilled> {
        let mut acts: Vec<(Arc<Job>, u64, u64)> = Vec::new();
        {
            let mut g = self.watching.lock().unwrap_or_else(|e| e.into_inner());
            for w in g.iter_mut() {
                // Settled by anyone else — it exited, the deadline ended it, a stop killed it. The
                // host's own reaper takes the record; this list only has to forget it.
                if !w.job.state().is_running() {
                    w.done = true;
                    continue;
                }
                // Read through the tree, which is where the one interface for "what does this
                // scope hold" lives, and record what it said: a polled job then shows its memory
                // in `job_list` exactly as a cgroup job does.
                let Some(used) = tree.memory_use(&w.job.lifetime().scope) else {
                    // Cannot say. Not "says zero": a reading that failed is a look that was taken,
                    // and a cap is never enforced by the reading that missed.
                    continue;
                };
                w.job.record_memory(used);
                if used.current <= w.cap {
                    // Back under the cap: the count resets. Below 90% rather than below the cap,
                    // because a job sitting at the cap and flickering under it is still at its cap.
                    if used.current.saturating_mul(100) <= w.cap.saturating_mul(90) {
                        w.over = false;
                    }
                    continue;
                }
                if !w.over {
                    w.over = true;
                    continue;
                }
                w.done = true;
                acts.push((Arc::clone(&w.job), w.cap, used.current));
            }
            g.retain(|w| !w.done);
        }

        let mut killed = Vec::new();
        for (job, cap, used) in acts {
            let scope = job.lifetime().scope;
            // Settled BEFORE the kill, in the order `kill_job_as` uses for the same reason: the
            // waiter thread is about to see a SIGKILL, and `signal 9` is the shape of what ended
            // the job rather than the reason. The sentence names both numbers, which is what a
            // person reads when a build stops.
            job.settle(JobState::Killed {
                by: format!(
                    "{MEMORY_CAP_KILL} — killed at {} (cap {})",
                    human_bytes(used),
                    human_bytes(cap)
                ),
            });
            let reaping = tree.end(&scope);
            // And the reversal `kill_job_as` makes: a settlement the kill could not make true is
            // not a fact, and a job still running is the session's to stop. The next look ends it
            // again — and says the same sentence, because it is the same reason.
            if !reaping.survivors.is_empty() {
                job.reopen();
                continue;
            }
            let record = CapKilled {
                job: job.id.clone(),
                used,
                cap,
                at: SystemTime::now(),
            };
            let mut g = self.killed.lock().unwrap_or_else(|e| e.into_inner());
            g.push(record.clone());
            let over = g.len().saturating_sub(super::host::RECORD_LIMIT);
            g.drain(..over);
            killed.push(record);
        }
        killed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn a_cap_the_host_wrote_is_held_as_written() {
        // The same number the cgroup path would have put in `memory.max`: this is not a second
        // policy with a second number of its own.
        assert_eq!(
            cap_to_hold(&MemoryCap::Capped(64 << 20), 16 * GIB),
            Some(64 << 20)
        );
        assert_eq!(cap_to_hold(&MemoryCap::Capped(1), 16 * GIB), Some(1));
    }

    #[test]
    fn no_cap_asked_for_is_the_poll_default_not_nothing() {
        // The R448 job: no `memory` argument on a host with no controller. `NotAsked` is exactly
        // the case the default exists for, and the default is a quarter of RAM up to 16 GiB.
        assert_eq!(cap_to_hold(&MemoryCap::NotAsked, 8 * GIB), Some(8 * GIB));
        assert_eq!(
            cap_to_hold(&MemoryCap::NotAsked, poll_default_cap(Some(32 * GIB))),
            Some(8 * GIB)
        );
        assert_eq!(
            cap_to_hold(&MemoryCap::NotAsked, poll_default_cap(Some(512 * GIB))),
            Some(16 * GIB),
            "a big box does not get a big default: 16 GiB is the ceiling"
        );
    }

    #[test]
    fn a_cap_the_tree_refused_is_left_as_the_tree_left_it() {
        // Not watched. This is the shape a Linux box with a cgroup tree and no delegated memory
        // controller gives every job at its 64 MiB default, and polling that would kill ordinary
        // builds on a box whose own cgroup already bounds the container.
        let uncapped = MemoryCap::Uncapped {
            asked: 64 << 20,
            why: "writing `memory.max` failed: Read-only file system".into(),
        };
        assert_eq!(cap_to_hold(&uncapped, 16 * GIB), None);
    }

    #[test]
    fn the_kill_names_the_number_it_reached_and_the_cap() {
        // The sentence the job's row ends with, checked as a whole because it is what a person
        // reads when a build stops: both numbers, and which is which.
        let by = format!(
            "{MEMORY_CAP_KILL} — killed at {} (cap {})",
            human_bytes(6 * GIB + (200 << 20)),
            human_bytes(4 * GIB)
        );
        assert_eq!(by, "its memory cap — killed at 6.2 GiB (cap 4 GiB)", "{by}");
    }
}
