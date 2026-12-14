//! How many subagents run at once: `[subagents] max_running` per root session's tree and
//! `daemon_max_running` over the whole daemon. A spawn over either waits for a slot or is
//! refused, by `when_full`. Queue is the default, as grok and omp do it.
//!
//! One tree's number is not only the config's: `/subagents N` sets a cap on the session that owns
//! the tree, kept in [`Admission::caps`] under the same address the counts live under, so every
//! session of that tree - the root and its grandchildren - is held to the same number, and the
//! sentence a refused spawn quotes is the number in force.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

use crate::leticode_config::ChildLimits;

/// The daemon's running-children counts, by tree. One per daemon, carried in [`super::trees::Trees`].
#[derive(Default)]
pub(crate) struct Admission {
    held: Mutex<Counts>,
    freed: Condvar,
}

#[derive(Default)]
struct Counts {
    total: usize,
    by_tree: HashMap<usize, usize>,
    /// A tree's running cap when it is NOT the config's: `/subagents N` on the session that owns the
    /// tree, keyed by the same address `by_tree` counts under. Absent = `[subagents] max_running`.
    caps: HashMap<usize, usize>,
    /// Who is waiting for a place, in the order they asked. See [`Admission::admit_or_wait`].
    waiting: VecDeque<Ticket>,
    next_ticket: u64,
}

/// A waiter's place in its tree's queue: the number it was given on arrival, and the tree it is
/// waiting in. Equality is the whole test - two waiters of one tree are ordered by `seq` alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticket {
    seq: u64,
    tree: usize,
}

/// One running child's place under the caps. Dropping it frees the place and wakes the queue.
pub(crate) struct Permit {
    from: Arc<Admission>,
    tree: usize,
}

impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Permit").field("tree", &self.tree).finish()
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut c = self.from.held.lock().unwrap_or_else(|e| e.into_inner());
        c.total = c.total.saturating_sub(1);
        if let Some(n) = c.by_tree.get_mut(&self.tree) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                c.by_tree.remove(&self.tree);
            }
        }
        drop(c);
        self.from.freed.notify_all();
    }
}

/// Which cap a spawn met, with the counts at that moment, for the refusal and the queue note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Full {
    pub(crate) tree_running: usize,
    pub(crate) daemon_running: usize,
    /// The limits WITH this tree's number in `per_tree`, which is the number `which()` quotes.
    pub(crate) limits: ChildLimits,
    /// Whether that number is a session's `/subagents` rather than the config's, so the sentence can
    /// say where the cap the spawn met came from.
    pub(crate) from_session: bool,
}

impl Full {
    /// The cap that is reached, in the config's own words.
    pub(crate) fn which(&self) -> String {
        if self.tree_running >= self.limits.per_tree {
            format!(
                "{} children of this session's tree are running and `[subagents] max_running` \
                 is {}{}",
                self.tree_running,
                self.limits.per_tree,
                if self.from_session {
                    " for this session (`/subagents`)"
                } else {
                    ""
                }
            )
        } else {
            format!(
                "{} children are running in this daemon and `[subagents] daemon_max_running` \
                 is {}",
                self.daemon_running, self.limits.per_daemon
            )
        }
    }
}

/// A tree's key: the address of the slot list every session of one tree shares.
pub(crate) fn tree_key(slots: &super::children::TaskSlots) -> usize {
    Arc::as_ptr(slots) as *const () as usize
}

impl Admission {
    /// The number of running children this tree is held to, and whether it is a session's own:
    /// `/subagents N` when the tree has one, `[subagents] max_running` otherwise. Read under the
    /// same lock as the counts, so a cap moved while a child waits is seen on that child's very
    /// next round - which is why `admit_or_wait` needs no way to re-read its limits.
    fn per_tree(c: &Counts, tree: usize, limits: ChildLimits) -> (usize, bool) {
        match c.caps.get(&tree).copied() {
            Some(n) => (n, true),
            None => (limits.per_tree, false),
        }
    }

    fn room(c: &Counts, tree: usize, limits: ChildLimits) -> Result<(), Full> {
        let tree_running = c.by_tree.get(&tree).copied().unwrap_or(0);
        let (per_tree, from_session) = Self::per_tree(c, tree, limits);
        // A cap of 0 would queue for ever; the parser refuses it and this clamps what a test hands in.
        if tree_running < per_tree.max(1) && c.total < limits.per_daemon.max(1) {
            return Ok(());
        }
        Err(Full {
            tree_running,
            daemon_running: c.total,
            limits: ChildLimits { per_tree, ..limits },
            from_session,
        })
    }

    /// Seed a tree's cap, at the open that touches the tree.
    ///
    /// `fresh` says this open CREATED the tree, and then the row IS the tree's cap, `None` included:
    /// a tree's key is a pointer address and a new `Vec` can land where a dead tree's stood, so a
    /// cap left behind by that tree must not be inherited by this one. Joining a tree that already
    /// exists sets only what the row actually says - a second session of one tree has no number of
    /// its own to impose on it.
    pub(crate) fn open_tree(&self, tree: usize, fresh: bool, cap: Option<usize>) {
        let mut c = self.held.lock().unwrap_or_else(|e| e.into_inner());
        match cap {
            Some(n) => {
                c.caps.insert(tree, n.max(1));
            }
            None if fresh => {
                c.caps.remove(&tree);
            }
            None => {}
        }
    }

    /// Move a tree's running cap, or clear it with `None` and put `[subagents] max_running` back in
    /// force. A raise wakes every waiter: the places it makes are real places, and the queue hands
    /// them out in the order the spawns asked. A lowering wakes them too, and they find the number
    /// smaller - a child already running keeps its place, which is the whole point.
    pub(crate) fn set_cap(self: &Arc<Self>, tree: usize, cap: Option<usize>) {
        {
            let mut c = self.held.lock().unwrap_or_else(|e| e.into_inner());
            match cap {
                Some(n) => {
                    c.caps.insert(tree, n.max(1));
                }
                None => {
                    c.caps.remove(&tree);
                }
            }
        }
        self.freed.notify_all();
    }

    /// The last session of a tree closed: the cap kept for it goes with it. A tree's key is the
    /// address of its slot list, so a new tree can land on the same one - `open_tree(fresh)` removes
    /// the stale entry there - but a daemon that ran many trees would otherwise hold one entry per
    /// tree it ever had, and a `/subagents` nobody can see any more would still be in the table.
    pub(crate) fn forget_tree(&self, tree: usize) {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .caps
            .remove(&tree);
    }

    /// The cap a session set on its tree, or `None` when the config's number is in force.
    pub(crate) fn cap_of(&self, tree: usize) -> Option<usize> {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .caps
            .get(&tree)
            .copied()
    }

    /// What a report shows: this tree's running children, the daemon's, and the spawns waiting for a
    /// place in this tree. One lock, so the three cannot be three different moments.
    pub(crate) fn snapshot(&self, tree: usize) -> (usize, usize, usize) {
        let c = self.held.lock().unwrap_or_else(|e| e.into_inner());
        (
            c.by_tree.get(&tree).copied().unwrap_or(0),
            c.total,
            c.waiting.iter().filter(|w| w.tree == tree).count(),
        )
    }

    fn take(self: &Arc<Self>, c: &mut Counts, tree: usize) -> Permit {
        c.total += 1;
        *c.by_tree.entry(tree).or_insert(0) += 1;
        Permit {
            from: self.clone(),
            tree,
        }
    }

    /// A place now, or which cap is full.
    pub(crate) fn try_admit(
        self: &Arc<Self>,
        tree: usize,
        limits: ChildLimits,
    ) -> Result<Permit, Full> {
        let mut c = self.held.lock().unwrap_or_else(|e| e.into_inner());
        Self::room(&c, tree, limits)?;
        Ok(self.take(&mut c, tree))
    }

    /// A place once one frees, or `None` when `given_up` says the wait is over (a stop, a kill).
    /// `given_up` is polled because a kill does not notify this condvar.
    ///
    /// The place goes to whoever asked first. `notify_all` wakes every waiter at once - a freed
    /// permit, and any move of the cap - and the first thread to wake would take the place no matter
    /// who queued before it, so a waiter holds a ticket and only takes a place while its ticket is at
    /// the front of its own tree's queue. The tree rather than the daemon because a waiter of a tree
    /// whose own cap is full must not hold up a tree that has room.
    pub(crate) fn admit_or_wait(
        self: &Arc<Self>,
        tree: usize,
        limits: ChildLimits,
        given_up: impl Fn() -> bool,
    ) -> Option<Permit> {
        let mut c = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let mut mine = Ticket { seq: 0, tree };
        let mut queued = false;
        loop {
            if given_up() {
                if queued {
                    c.waiting.retain(|w| *w != mine);
                }
                return None;
            }
            if !queued {
                mine.seq = c.next_ticket;
                c.next_ticket += 1;
                c.waiting.push_back(mine);
                queued = true;
            }
            let front = match c.waiting.iter().find(|w| w.tree == tree) {
                Some(first) => *first == mine,
                None => true,
            };
            if front && Self::room(&c, tree, limits).is_ok() {
                c.waiting.retain(|w| *w != mine);
                let place = self.take(&mut c, tree);
                // The queue's head just changed, and the next one may fit - under a cap the operator
                // raised while this spawn was parked, nothing else would wake them until a child ends.
                drop(c);
                self.freed.notify_all();
                return Some(place);
            }
            c = self
                .freed
                .wait_timeout(c, std::time::Duration::from_millis(200))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// A place whatever the caps say, for a child whose place was never this tree's to sell: the
    /// review queue's reopen of a recorded run, which `[queue] reviewers_at_once` caps on its own,
    /// and which this tree counts without counting against it. Nothing else forces: a MESSAGE that
    /// starts a turn of a child which has answered admits under the caps
    /// (`HarnessTaskRunner::place_for_a_message`), and so does a restart-restore
    /// (`HarnessTaskRunner::restore_admit`).
    pub(crate) fn force(self: &Arc<Self>, tree: usize) -> Permit {
        let mut c = self.held.lock().unwrap_or_else(|e| e.into_inner());
        self.take(&mut c, tree)
    }

    #[cfg(test)]
    pub(crate) fn running(&self) -> usize {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).total
    }
}

/// How a spawn was let in: with its place, waiting for one, or outside the caps (the review
/// queue's reviewers, which `[queue] reviewers_at_once` caps on its own).
pub(crate) enum Admit {
    Now(Permit),
    Wait(ChildLimits),
    Exempt,
}

/// An objective as the duplicate check compares it: case and spacing do not make a new task.
pub(crate) fn normalised_objective(prompt: &str) -> String {
    prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', '!', '?'])
        .to_lowercase()
}
