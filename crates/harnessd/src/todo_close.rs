//! The daemon's close guard for `todo_write`: a row marked done while its work is still open is
//! refused, from the facts this daemon holds. See `docs/board-lanes.md`.

use letibot_sessionlog::event::{QueueSnapshot, TodoEntry};
use letibot_sessionlog::lane::{CloseFacts, LaneFacts, row_blockers};
use letibot_tokencore::store::TodoItem;
use letibot_tools::builtins::jobs::JobTable;
use letibot_tools::builtins::todo::{ChildTodos, CloseGuard};

use crate::config::StoreAt;

/// The daemon's facts for the close guard: the queue from the store, the children and jobs from
/// the resolvers the tool already holds.
pub struct StoreCloseGuard {
    at: Option<StoreAt>,
}

impl StoreCloseGuard {
    pub fn new(at: Option<StoreAt>) -> Self {
        StoreCloseGuard { at }
    }
}

impl CloseGuard for StoreCloseGuard {
    fn blockers(
        &self,
        row: &TodoItem,
        board: &[TodoItem],
        jobs: Option<&dyn JobTable>,
        children: Option<&dyn ChildTodos>,
    ) -> Vec<String> {
        // Most rows wait on nothing, and those need no store read.
        if row.needs.is_empty() && row.when.is_none() {
            return Vec::new();
        }
        let snap = self
            .at
            .as_ref()
            .and_then(|at| at.open_existing().ok())
            .map(|store| crate::mergequeue::snapshot(&store))
            .unwrap_or_default();
        blockers_of(row, board, jobs, children, &snap)
    }
}

/// The blockers of one stored row, from a queue snapshot and the tool's own resolvers. The bridge's
/// seat calls it too: it holds other resolvers and the same rule.
pub fn blockers_of(
    row: &TodoItem,
    board: &[TodoItem],
    jobs: Option<&dyn JobTable>,
    children: Option<&dyn ChildTodos>,
    snap: &QueueSnapshot,
) -> Vec<String> {
    let facts = Seen {
        jobs,
        children,
        queue: LaneFacts::from_snapshot(snap, 0),
    };
    stored_blockers(row, board, &facts)
}

/// The close rule over stored rows, for a door that holds the board as the store spells it.
pub fn stored_blockers(row: &TodoItem, board: &[TodoItem], facts: &dyn CloseFacts) -> Vec<String> {
    let wire = |t: &TodoItem| crate::harness::Harness::todo_entry(t.clone());
    let board: Vec<TodoEntry> = board.iter().map(wire).collect();
    row_blockers(&wire(row), &board, facts)
        .iter()
        .map(|b| b.sentence())
        .collect()
}

/// The tool's resolvers and the queue snapshot, as the close rule asks them.
struct Seen<'a> {
    jobs: Option<&'a dyn JobTable>,
    children: Option<&'a dyn ChildTodos>,
    queue: LaneFacts<'a>,
}

impl CloseFacts for Seen<'_> {
    fn child_running(&self, id: &str) -> Option<bool> {
        self.children?.child_running(id)
    }

    fn job_running(&self, handle: &str) -> Option<bool> {
        self.jobs?.look(handle).ok().map(|found| found.running)
    }

    fn queue_open(&self, id: &str) -> Option<bool> {
        self.queue.queue_open(id)
    }

    fn open_pr(&self, queue: Option<&str>, child: Option<&str>) -> Option<String> {
        self.queue.open_pr(queue, child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::event::QueueMerge;
    use letibot_tokencore::store::{TodoBy, TodoNeed, TodoStatus};

    struct Children(bool);

    impl ChildTodos for Children {
        fn upsert_child(
            &self,
            _target: &str,
            _rows: &[(String, TodoStatus, Vec<TodoNeed>)],
        ) -> Result<Vec<TodoItem>, String> {
            Err("not here".into())
        }

        fn child_running(&self, _id: &str) -> Option<bool> {
            Some(self.0)
        }
    }

    fn row(needs: Vec<TodoNeed>) -> TodoItem {
        TodoItem {
            content: "land the port".into(),
            status: TodoStatus::Completed,
            by: TodoBy::Model,
            when: None,
            needs,
        }
    }

    #[test]
    fn a_running_child_is_open_work_and_an_idle_one_is_not() {
        let r = row(vec![TodoNeed::Child { id: "s-1".into() }]);
        let of = |running| {
            blockers_of(
                &r,
                std::slice::from_ref(&r),
                None,
                Some(&Children(running)),
                &QueueSnapshot::default(),
            )
        };
        assert_eq!(of(true), vec!["child s-1 is still running".to_string()]);
        assert!(of(false).is_empty());
    }

    #[test]
    fn a_gating_queue_row_is_open_work_and_a_landed_one_is_not() {
        let r = row(vec![TodoNeed::Queue { id: "m-1".into() }]);
        let of = |state: &str| {
            let snap = QueueSnapshot {
                merges: vec![QueueMerge {
                    id: "m-1".into(),
                    state: state.into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            blockers_of(&r, std::slice::from_ref(&r), None, None, &snap)
        };
        assert_eq!(of("gating"), vec!["waits on queue m-1".to_string()]);
        assert!(of("landed").is_empty());
    }
}
