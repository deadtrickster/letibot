//! `todo_write`: the session's plan, as a board with one half per author - the model, the
//! operator, a parent session, the merge queue - where a row is addressed by its own words and
//! nothing removes one. The harness persists the board and watches its version. `todo_read` is
//! the same board, drawn whole and changed by nothing, so a session can look at it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use letibot_tokencore::store::{
    TODO_ROW_MAX_BYTES, TODO_ROWS_MAX, TodoBy, TodoCondition, TodoItem, TodoNeed, TodoStatus,
};
use serde_json::{Value, json};

use crate::builtins::jobs::{JobLookup, JobTable, TASK_ID_SHAPE, seat_task_shaped};
use crate::runtime::{Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// The idle plan check's schedule, beside the board it reads: a harnessd session and a bridge seat
/// serve the same rule, so neither keeps a copy.
pub mod nag;
pub use nag::{
    NAG_REPEAT_CAP, NagHold, NagTimings, OPERATOR_ADD_NAG_AFTER, QueueNews, STUCK_REPEAT,
    TODO_NAG_AFTER, TodoNagClock, nag_should_arm, the_check_may_ask_about, the_nag_input,
    the_plan_as_a_key, the_plan_as_checked,
};

/// The other boards a `todo` wait may name - an external seat's or another session's of this
/// project - read by the tool, by the daemon's sweep and by the bridge's.
pub mod boards;
pub use boards::{Board, board_of, check_wait, folder_words, handle_words, wait_ended};

/// The OPERATOR's decision, read from artifactd: the back half of a `decision` wait. The board
/// holds the edge; this reads the vetting page's document and says what it decides, for the
/// daemon's sweep and the bridge's.
pub mod decisions;

/// Every wait a row can name, in one list: the `kind` of a `needs` entry, a top-level `wait_on`
/// key, and the key of the `wait_on` an entry carries are one set of waits, and this is it.
/// `answered` is not here because only the operator's answer writes one, and `ask` is not because
/// only `wait_on` may make one - it posts a question in a room.
pub(crate) const NEED_KINDS: [&str; 10] = [
    "row", "child", "job", "monitor", "operator", "external", "pid", "todo", "queue", "decision",
];

/// The one wait only `wait_on` may carry - see [`NEED_KINDS`].
pub(crate) const ASK_KIND: &str = "ask";

/// The two keys of a `wait_on` entry that are not waits: the row it is for, and `detach`.
const WAIT_ON_OWN_KEYS: [&str; 2] = ["content", "detach"];

/// Whether a `wait_on` entry may carry `key`: one of the waits [`NEED_KINDS`] names, the `ask` that
/// only this door may make, or the entry's own row and `detach`. The one rule the parser and the
/// schema both read, so a kind added to the list is a key in both doors.
fn is_wait_on_key(key: &str) -> bool {
    WAIT_ON_OWN_KEYS.contains(&key) || key == ASK_KIND || NEED_KINDS.contains(&key)
}

/// The session's todo list, shared between the tool that writes it and the
/// harness that persists and announces it.
pub struct TodoBoard {
    todos: Mutex<Vec<TodoItem>>,
    /// The operator's rows, kept beside the model's: one board with two halves, and `snapshot`
    /// is their union, so every reader picks them up without knowing they exist. Separate from
    /// `todos` because a write to that vector is scoped to the model's own rows.
    operator: Mutex<Vec<TodoItem>>,
    /// A parent session's rows on this board, kept apart from the model's own: the whole-list
    /// contract is about your own rows, so a parent's write is scoped to its authorship
    /// ([`TodoBoard::upsert_parent`]) and never reaches the child's plan or the operator's rows.
    parent: Mutex<Vec<TodoItem>>,
    /// The merge queue's rows: the only half that is a view, replaced from the store on every
    /// pass ([`TodoBoard::set_queue`]) rather than accumulated. An entry's state lives in the
    /// store's own tables, so anything that counts the queue counts those and not this.
    queue: Mutex<Vec<TodoItem>>,
    version: AtomicU64,
    /// Whether a reply of this session has already carried the wait-semantics paragraph.
    /// The board lives and dies with the session, so "once" here is once per session; a flag on
    /// the TOOL would not do, because a bridge rebuilds its tool on every call.
    waits_prose: AtomicBool,
    /// Whether a reply of this session has already warned about rows a `todos` call left
    /// out. Same reasoning as [`Self::waits_prose`].
    left_out_said: AtomicBool,
    /// How many `todo_write` calls are mid-flight on this board. A call is not one write: an `ask`'s
    /// edge lands AFTER the room has taken the question, so a reader landing between the two writes
    /// sees a row moved and its wait not yet there - the moment the plan check was naming the row
    /// from. The check stands down while this is non-zero.
    in_flight: AtomicUsize,
}

/// The guard [`TodoBoard::hold_write`] returns: while it is alive the board is mid-write and the plan
/// check does not fire. Nothing is queued behind it - a check skipped for one call is simply rearmed
/// by whoever owns the clock, on the next pass.
pub struct BoardWriteGuard<'a> {
    board: &'a TodoBoard,
}

impl Drop for BoardWriteGuard<'_> {
    fn drop(&mut self) {
        self.board.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

impl TodoBoard {
    /// Start with a list, split by author: a resumed session's rows must land back in the half
    /// that owns them, or the model's own write would take the operator's rows for its own.
    pub fn new(initial: Vec<TodoItem>) -> Self {
        let mut mine = Vec::new();
        let mut told = Vec::new();
        let mut theirs = Vec::new();
        let mut queued = Vec::new();
        for t in initial {
            match t.by {
                TodoBy::Model => mine.push(t),
                // A driver's rows are told work too, and share the parent's half.
                TodoBy::Parent(_) | TodoBy::Peer(_) => told.push(t),
                TodoBy::Operator => theirs.push(t),
                // The queue's rows are restored like any other, and that is safe precisely
                // because they are a view: whatever the store's todo table held survives a restart
                // until the daemon's next pass replaces the half from the queue's own tables.
                TodoBy::Queue => queued.push(t),
            }
        }
        TodoBoard {
            todos: Mutex::new(mine),
            parent: Mutex::new(told),
            operator: Mutex::new(theirs),
            queue: Mutex::new(queued),
            version: AtomicU64::new(0),
            waits_prose: AtomicBool::new(false),
            left_out_said: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
        }
    }

    /// Hold the board for the length of one `todo_write` call: from the write that moves the rows to
    /// the last edge the call attaches. [`Self::write_in_flight`] is what the plan check reads, and
    /// the guard's `Drop` is what lets it back.
    pub fn hold_write(&self) -> BoardWriteGuard<'_> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        BoardWriteGuard { board: self }
    }

    /// Whether a `todo_write` call is mid-flight on this board - its rows are written and a wait it
    /// attaches has not landed yet. The plan check reads this at the moment it would fire: a row read
    /// inside that window is a row asked about a moment before the wait it is in progress for
    /// registers.
    pub fn write_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst) > 0
    }

    /// Takes the once-per-session right to say the wait-semantics paragraph. The first call
    /// that attaches a wait on this board gets `true` and every later one gets `false`, so the
    /// manual rides a reply once and never repeats.
    pub fn take_waits_prose(&self) -> bool {
        !self.waits_prose.swap(true, Ordering::SeqCst)
    }

    /// Takes the once-per-session right to warn about rows a `todos` call left out. Callers
    /// only take it when there IS an open row left out, so a call that omits nothing (or only
    /// finished rows) leaves the right unspent.
    pub fn take_left_out_warning(&self) -> bool {
        !self.left_out_said.swap(true, Ordering::SeqCst)
    }

    /// The operator's half, replaced wholesale: a head sends its whole list on every change, and
    /// a delta protocol would be a second source of truth. The resource bounds are not checked
    /// here - a replace carries rows written before them, and one of them must stay closeable.
    pub fn set_operator(&self, todos: Vec<TodoItem>) -> u64 {
        *self.operator.lock().unwrap_or_else(|e| e.into_inner()) = todos;
        self.version.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Move the state of rows on the model's half, the operator's, or both, all or nothing:
    /// every quote resolves before any is applied, because a partial write leaves the two halves
    /// drifted. It sets state and never membership, and the version moves only when a row changed.
    pub fn set_states_on_both_halves(
        &self,
        mine: &[(String, TodoStatus)],
        theirs: &[(String, TodoStatus)],
    ) -> Result<(usize, usize), String> {
        let moved = self.write(&Changes {
            mine,
            theirs,
            ..Changes::default()
        })?;
        Ok((moved.mine, moved.theirs))
    }

    /// ONE WRITE, whatever one `todo_write` call asks for: rows, states and waits resolved whole
    /// before any of it lands, applied under one pair of locks with one version bump. A reader sees
    /// the call's whole effect or none of it, and one bump is one announcement.
    ///
    /// The bump and the store's `put_todos` are NOT one transaction: `Harness::flush_todos` writes
    /// the whole board at the next round boundary, so the store holds a whole board, never half a
    /// call. A call that carries asks has two writes by design - see [`TodoWriteTool::post_asks`].
    pub fn write(&self, ch: &Changes<'_>) -> Result<Moved, String> {
        let mut model = self.todos.lock().unwrap_or_else(|e| e.into_inner());
        let mut operator = self.operator.lock().unwrap_or_else(|e| e.into_inner());
        // THE WHOLE CALL LANDS ON COPIES, and the halves are only replaced once every part of it has
        // resolved: the list may add a row, the states may move one, and a wait three arguments
        // later may refuse - a refusal must have nothing to undo.
        let mut next_model = model.clone();
        let mut next_operator = operator.clone();
        // The states first and the list after, which is the order these two arguments had when they
        // were two calls: a row the list restates still wins over a state moved beside it.
        let my_plan = resolve_plan(&next_model, ch.mine, "your own")?;
        let their_plan = resolve_plan(&next_operator, ch.theirs, "the operator's")?;
        let mine = apply_states(&mut next_model, my_plan);
        let theirs = apply_states(&mut next_operator, their_plan);
        let renamed = rename_in(&mut next_model, ch.renames);
        let list = renamed + ch.list.map_or(0, |rows| upsert_into(&mut next_model, rows));
        // And the waits against the board this call has just written, so a row the same call adds
        // can carry its wait in the same breath - which is the call the operator reported.
        let (waits_mine, waits_theirs) =
            self.apply_waits(&mut next_model, &mut next_operator, ch.waits)?;
        let moved = Moved {
            list,
            mine,
            theirs,
            waits_mine,
            waits_theirs,
        };
        if moved.any() {
            *model = next_model;
            *operator = next_operator;
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        Ok(moved)
    }

    /// The operator's half alone - the shape a caller that has only their rows to move wants,
    /// and the one this board's own tests and the `operator` field had before `update` existed.
    pub fn set_operator_states(&self, updates: &[(String, TodoStatus)]) -> Result<usize, String> {
        self.set_states_on_both_halves(&[], updates)
            .map(|(_, theirs)| theirs)
    }

    /// The operator's door for a row that is not theirs: `/todo postpone|resume` on a model's
    /// row. State only, never membership, and the model's half only - a parent's row is its
    /// author's to retire, so a head refuses one by name rather than writing a silence.
    pub fn set_states(&self, updates: &[(String, TodoStatus)]) -> Result<usize, String> {
        let mut half = self.todos.lock().unwrap_or_else(|e| e.into_inner());
        // Resolve every update BEFORE any is applied - see `set_operator_states` on ALL OR NOTHING:
        // a call that names one good row and one bad one moves neither.
        let mut plan: Vec<(usize, TodoStatus)> = Vec::new();
        for (asked, status) in updates {
            let want = asked.trim();
            let hits: Vec<usize> = half
                .iter()
                .enumerate()
                .filter(|(_, t)| t.content.trim() == want)
                .map(|(i, _)| i)
                .collect();
            match hits.as_slice() {
                [one] => plan.push((*one, *status)),
                [] => {
                    return Err(format!(
                        "no row of the model's says `{want}` — it may have rewritten its plan since \
                         you named it, and a name that matches nothing is not a row to move."
                    ));
                }
                _ => {
                    return Err(format!(
                        "`{want}` is TWO of the model's rows, so which one changes is not something \
                         this can know. Quote the one you mean."
                    ));
                }
            }
        }
        let mut changed = 0usize;
        for (i, status) in plan {
            if half[i].status != status {
                half[i].status = status;
                changed += 1;
            }
        }
        if changed > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        Ok(changed)
    }

    /// Put one more edge on a row of the model's, by its exact words: what `queue enqueue` does when
    /// it is given a `todo`, so the row it names waits on the queue row the call answered with. The
    /// row has to be there - an edge on words nobody wrote waits for nothing. Answers whether the
    /// row MOVED: an edge it already carries is no-op, so a second enqueue of the same branch is
    /// not a second wait, a second flush or a second note.
    pub fn attach(&self, content: &str, need: TodoNeed) -> Result<bool, String> {
        let want = content.trim();
        let mut half = self.todos.lock().unwrap_or_else(|e| e.into_inner());
        let hits: Vec<usize> = half
            .iter()
            .enumerate()
            .filter(|(_, t)| t.content.trim() == want)
            .map(|(i, _)| i)
            .collect();
        match hits.as_slice() {
            [one] => {
                // The compare-and-set: the edge's presence IS the state this writes, so the write
                // is skipped when it already holds - and the version, which is what announces the
                // board, does not move for a wait that was already there.
                if half[*one].needs.contains(&need) {
                    return Ok(false);
                }
                half[*one].needs.push(need);
                self.version.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            }
            [] => Err(format!(
                "no row of the plan says `{want}` — a queue wait names the row's exact words, as \
                 `todo` lists them"
            )),
            _ => Err(format!(
                "`{want}` is two rows of the plan, so which one waits is not knowable; quote the \
                 one you mean"
            )),
        }
    }

    /// Attach a wait to a row already on the board, or take its waits off. A wait is an edge on
    /// [`TodoItem::needs`] and nothing else: words and status never move, and detach takes off
    /// the child and job edges while leaving the row edges. The caller checks the handle.
    pub fn set_waits(&self, plan: &[(String, Wait)]) -> Result<(usize, usize), String> {
        let moved = self.write(&Changes {
            waits: plan,
            ..Changes::default()
        })?;
        Ok((moved.waits_mine, moved.waits_theirs))
    }

    /// The `wait_on` half of a call, applied to the halves [`TodoBoard::write`] has already written
    /// its states and its list onto. Resolves every quote before touching a row, so a plan with one
    /// bad name moves nothing; an edge the row already carries is not a change, which is the
    /// compare-and-set that keeps a second attach from being a second announcement.
    fn apply_waits(
        &self,
        model: &mut [TodoItem],
        operator: &mut [TodoItem],
        plan: &[(String, Wait)],
    ) -> Result<(usize, usize), String> {
        // Resolve every quote BEFORE any row moves - see `set_states_on_both_halves` on ALL OR
        // NOTHING.
        let mut resolved: Vec<(bool, usize, &Wait)> = Vec::with_capacity(plan.len());
        for (asked, wait) in plan {
            let (is_mine, at) = self.resolve_wait_row(model, operator, asked.trim())?;
            resolved.push((is_mine, at, wait));
        }
        // A question the operator already answered on this row is not asked again. Checked
        // before anything moves, for the all-or-nothing rule above: the answer is quoted back, so
        // the model reads what it was told instead of re-asking it.
        for (is_mine, at, wait) in &resolved {
            if let Wait::On(TodoNeed::Operator { question, .. }) = wait {
                let row = if *is_mine {
                    &model[*at]
                } else {
                    &operator[*at]
                };
                if let Some(reply) = answered_reply(row, question) {
                    return Err(format!(
                        "the operator already answered \"{}\" on `{}`: {reply}. Act on that \
                         answer; ask a different question if it raised one.",
                        question.trim(),
                        row.content.trim()
                    ));
                }
            }
        }
        let (mut mine_moved, mut theirs_moved) = (0usize, 0usize);
        for (is_mine, at, wait) in resolved {
            let row = if is_mine {
                &mut model[at]
            } else {
                &mut operator[at]
            };
            let changed = match wait {
                // A question on a row replaces the question it was asking, if it was asking
                // one: one row, one thing the operator is asked about it at a time, so a re-worded
                // question is the model correcting itself rather than a second card.
                Wait::On(TodoNeed::Operator { question, options }) => {
                    let same = row.needs.iter().any(|n| {
                        matches!(n, TodoNeed::Operator { question: q, options: o }
                            if q == question && o == options)
                    });
                    if same {
                        false
                    } else {
                        row.needs
                            .retain(|n| !matches!(n, TodoNeed::Operator { .. }));
                        row.needs.push(TodoNeed::Operator {
                            question: question.clone(),
                            options: options.clone(),
                        });
                        true
                    }
                }
                // An external wait replaces the row's last one and restarts its quiet window: a
                // re-attach is the model saying the outside thing is still in the way.
                Wait::On(need @ TodoNeed::External { .. }) => {
                    row.needs
                        .retain(|n| !matches!(n, TodoNeed::External { .. }));
                    row.needs.push(need.clone());
                    true
                }
                // A decision wait is the same one wait per row: re-attaching it with a wider set of
                // keys is the model correcting the wait, not a second one. An attach of the wait it
                // already holds is no change - only the sweep's progress line differs, and that is
                // decoration on the row.
                Wait::On(need @ TodoNeed::Decision { .. }) => {
                    if row.needs.iter().any(|n| decisions::same_wait(n, need)) {
                        false
                    } else {
                        row.needs
                            .retain(|n| !matches!(n, TodoNeed::Decision { .. }));
                        row.needs.push(need.clone());
                        true
                    }
                }
                Wait::On(need) => {
                    if row.needs.contains(need) {
                        false
                    } else {
                        row.needs.push(need.clone());
                        true
                    }
                }
                // Detach also drops the operator's question, for a model that worked the answer
                // out itself. An ANSWER stays: it is the operator's word on the row, not a wait. An
                // ASK goes, and A's own pass withdraws it in the room so the peer is not nagged.
                Wait::Detach => {
                    let before = row.needs.len();
                    row.needs.retain(|n| {
                        !matches!(
                            n,
                            TodoNeed::Job { .. }
                                | TodoNeed::Monitor { .. }
                                | TodoNeed::Child { .. }
                                | TodoNeed::Operator { .. }
                                | TodoNeed::Ask { .. }
                                | TodoNeed::External { .. }
                                | TodoNeed::Pid { .. }
                        )
                    });
                    row.needs.len() != before
                }
            };
            if changed {
                if is_mine {
                    mine_moved += 1;
                } else {
                    theirs_moved += 1;
                }
            }
        }
        Ok((mine_moved, theirs_moved))
    }

    /// Which row of the two halves a wait's quote names, and on which half: exactly one row is the
    /// answer, none is refused with the rows the board does hold, and two are refused with both
    /// counts. One rule, because [`TodoBoard::wait_lands`] has to answer before a question is asked
    /// in a room and [`TodoBoard::write`] has to answer before an edge is written.
    fn resolve_wait_row(
        &self,
        model: &[TodoItem],
        operator: &[TodoItem],
        want: &str,
    ) -> Result<(bool, usize), String> {
        let hits = |half: &[TodoItem]| -> Vec<usize> {
            half.iter()
                .enumerate()
                .filter(|(_, t)| t.content.trim() == want)
                .map(|(i, _)| i)
                .collect()
        };
        let (mine, theirs) = (hits(model), hits(operator));
        match (mine.as_slice(), theirs.as_slice()) {
            ([one], []) => Ok((true, *one)),
            ([], [one]) => Ok((false, *one)),
            ([], []) => {
                // Say WHY a row that is on the board is not reachable, when it is: a parent's or the
                // queue's row is there, and *no such row* about it would send the model hunting for
                // words it already quoted right.
                let elsewhere = |half: &Mutex<Vec<TodoItem>>| {
                    half.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .iter()
                        .any(|t| t.content.trim() == want)
                };
                if elsewhere(&self.parent) {
                    return Err(format!(
                        "`{want}` is a row your PARENT wrote, and its edges are the parent's: it restates them on its next write, so a wait put on it here would vanish under you. Say in your reply what it is waiting on."
                    ));
                }
                if elsewhere(&self.queue) {
                    return Err(format!(
                        "`{want}` is the merge queue's row, written from the store on every pass — nothing on this board can make it wait."
                    ));
                }
                let have = some_rows(
                    model.iter().chain(operator.iter()).map(|t| {
                        (
                            String::new(),
                            t.content.as_str(),
                            t.status != TodoStatus::Completed,
                        )
                    }),
                    want,
                    8,
                );
                Err(if have.is_empty() {
                    format!(
                        "no row says `{want}` — the board has no rows of yours or the operator's at all."
                    )
                } else {
                    format!("no row of yours or the operator's says `{want}`. The rows are: {have}")
                })
            }
            _ => Err(format!(
                "`{want}` is {} rows — {} of yours and {} of the operator's — so which one waits is not something this can know. Quote the one you mean exactly.",
                mine.len() + theirs.len(),
                mine.len(),
                theirs.len()
            )),
        }
    }

    /// Whether a wait would land on exactly one row of the board as it stands, in the words the
    /// write itself would refuse with. Asked BEFORE a question goes to a room, so that a call naming
    /// a row that is not there - or two that answer to it - is refused while nothing has been posted
    /// and nothing of the call has to be taken back.
    pub fn wait_lands(&self, content: &str) -> Result<(), String> {
        // The same lock order `write` takes, or the two would deadlock against each other.
        let model = self.todos.lock().unwrap_or_else(|e| e.into_inner());
        let operator = self.operator.lock().unwrap_or_else(|e| e.into_inner());
        self.resolve_wait_row(&model, &operator, content.trim())
            .map(|_| ())
    }

    /// The operator's half alone, for a caller that needs to tell the two apart.
    pub fn operator_snapshot(&self) -> Vec<TodoItem> {
        self.operator
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The rows a parent has put on this board, as a sibling reader sees them - the child
    /// cannot act on them (no field of `todo_write` aims at this half), but the tests and the
    /// daemon-side resolver both need to say what survived.
    pub fn parent_snapshot(&self) -> Vec<TodoItem> {
        self.parent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The merge queue's rows as they stand, for a reader that wants the queue rather than the
    /// board.
    pub fn queue_snapshot(&self) -> Vec<TodoItem> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Set the queue's half rather than merge it: the one writer of that half, and the only door
    /// that takes a row off. A queue row is the queue as seen from a session, not a record of
    /// work somebody chose to do, so the record itself stays in the store's tables.
    pub fn set_queue(&self, rows: Vec<TodoItem>) -> usize {
        let n = rows.len();
        let mut half = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        // Same rows, same order, same states: not an event. The daemon writes this half on every
        // pass, and a publish per pass would put a `TodosUpdated` on every head twice a minute for a
        // queue that is standing still. `TodoItem` is `PartialEq`, so this is the whole reading.
        if *half != rows {
            *half = rows;
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        n
    }

    /// Replace the room's rows, one per item the session holds: the only door that takes one of
    /// the model's own rows away. Retirement goes by the room edge on the row rather than by a
    /// record of what was written, so a board rebuilt from the store still finds them.
    pub fn set_room_rows(&self, rows: Vec<(u64, TodoItem)>) -> usize {
        let n = rows.len();
        let mut half = self.todos.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        let held: BTreeSet<u64> = rows.iter().map(|(item, _)| *item).collect();
        // The items this session no longer holds take their rows with them - found by the edge
        // the pass put on them, which is on the row whether it is quiet or loud.
        let before = half.len();
        half.retain(|t| {
            let gone = crate::builtins::todo::room_items(t)
                .iter()
                .any(|item| !held.contains(item));
            !gone
        });
        if half.len() != before {
            changed = true;
        }
        for (_, row) in rows {
            let want = row.content.trim().to_string();
            // The pass's own edge, and the only one it owns on a row.
            let edge: Vec<TodoNeed> = row
                .needs
                .iter()
                .filter(|n| matches!(n, TodoNeed::Room { .. }))
                .cloned()
                .collect();
            match half.iter_mut().find(|t| t.content.trim() == want) {
                // Reused: the words are the key, so this is the same row - the pass's edge and
                // the row's state are what it has to say, and nothing else moves. Any other edge on
                // the row (a `Row`, a `Job`, a question) is the model's or the operator's and stays.
                Some(had) => {
                    let mut needs: Vec<TodoNeed> = had
                        .needs
                        .iter()
                        .filter(|n| !matches!(n, TodoNeed::Room { .. }))
                        .cloned()
                        .collect();
                    needs.extend(edge);
                    if had.needs != needs || had.status != row.status {
                        had.needs = needs;
                        had.status = row.status;
                        changed = true;
                    }
                }
                None => {
                    half.push(row);
                    changed = true;
                }
            }
        }
        if changed {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        n
    }

    /// Replace the asks this session owes an answer to: one row per open ask, keyed by the ask's
    /// id on the row (`Owed`). The counterpart of [`TodoBoard::set_room_rows`]: the key is on the
    /// row, so a board rebuilt from the store still retires a row whose ask has ended.
    pub fn set_ask_rows(&self, rows: Vec<(u64, TodoItem)>) -> usize {
        let n = rows.len();
        let mut half = self.todos.lock().unwrap_or_else(|e| e.into_inner());
        let held: BTreeSet<u64> = rows.iter().map(|(ask, _)| *ask).collect();
        let before = half.len();
        half.retain(|t| owed_asks(t).iter().all(|ask| held.contains(ask)));
        let mut changed = half.len() != before;
        for (_, row) in rows {
            let want = row.content.trim().to_string();
            let edge: Vec<TodoNeed> = row
                .needs
                .iter()
                .filter(|n| matches!(n, TodoNeed::Owed { .. }))
                .cloned()
                .collect();
            match half.iter_mut().find(|t| t.content.trim() == want) {
                Some(had) => {
                    let mut needs: Vec<TodoNeed> = had
                        .needs
                        .iter()
                        .filter(|n| !matches!(n, TodoNeed::Owed { .. }))
                        .cloned()
                        .collect();
                    needs.extend(edge);
                    if had.needs != needs || had.status != row.status {
                        had.needs = needs;
                        had.status = row.status;
                        changed = true;
                    }
                }
                None => {
                    half.push(row);
                    changed = true;
                }
            }
        }
        if changed {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        n
    }

    /// Every ask the pass last wrote a row for, on either side. What A's pass compares against the
    /// asks the room still holds open to decide what to take back.
    pub fn asks_on_the_board(&self) -> BTreeSet<u64> {
        let mut out = BTreeSet::new();
        for half in [&self.todos, &self.operator, &self.parent] {
            let half = half.lock().unwrap_or_else(|e| e.into_inner());
            for row in half.iter() {
                for need in &row.needs {
                    match need {
                        TodoNeed::Ask { ask, .. } => {
                            out.insert(*ask);
                        }
                        TodoNeed::Owed { ask } => {
                            out.insert(*ask);
                        }
                        _ => {}
                    }
                }
            }
        }
        out
    }

    /// The open rows (pending or in progress) that carry ask `ask`, by their words: what a settle's
    /// note names, and what the pass reads BEFORE it settles them.
    pub fn rows_with_ask(&self, ask: u64) -> Vec<String> {
        let mut out = Vec::new();
        for half in [&self.todos, &self.operator, &self.parent] {
            let half = half.lock().unwrap_or_else(|e| e.into_inner());
            out.extend(
                half.iter()
                    .filter(|t| {
                        matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress)
                            && carries_ask(t, ask)
                    })
                    .map(|t| t.content.trim().to_string()),
            );
        }
        out
    }

    /// Raise the operator's question about `ask` on every row that carries it (`on`), or take it
    /// off. Matched by the question's own words, so a row's own question about the operator is
    /// never touched by a card the room pass put there. Returns how many rows moved.
    pub fn escalate_ask(&self, ask: u64, question: &str, on: bool) -> usize {
        let want = question.trim();
        let mut moved = 0;
        for half in [&self.todos, &self.operator, &self.parent] {
            let mut half = half.lock().unwrap_or_else(|e| e.into_inner());
            for row in half.iter_mut().filter(|t| carries_ask(t, ask)) {
                let has = row.needs.iter().any(
                    |n| matches!(n, TodoNeed::Operator { question: q, .. } if q.trim() == want),
                );
                if on && !has {
                    row.needs.push(TodoNeed::Operator {
                        question: want.to_string(),
                        options: Vec::new(),
                    });
                    moved += 1;
                } else if !on && has {
                    row.needs.retain(|n| {
                        !matches!(n, TodoNeed::Operator { question: q, .. } if q.trim() == want)
                    });
                    moved += 1;
                }
            }
        }
        if moved > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        moved
    }

    /// A parent's write: an upsert scoped to the parent's own authorship, so the child's rows,
    /// the operator's rows and every other author's are untouched and nothing is deleted. A new
    /// row is resource-checked here, before anything is pushed.
    pub fn upsert_parent(
        &self,
        rows: &[(String, TodoStatus, Vec<TodoNeed>)],
        by: &TodoBy,
    ) -> Result<usize, String> {
        let mut half = self.parent.lock().unwrap_or_else(|e| e.into_inner());
        check_rows(&half, rows)?;
        let mut changed = 0usize;
        for (content, status, needs) in rows {
            let want = content.trim();
            if let Some(hit) = half
                .iter_mut()
                .find(|t| t.by == *by && t.content.trim() == want)
            {
                let needs = keep_answers(&hit.needs, needs);
                if hit.status != *status || hit.needs != needs {
                    hit.status = *status;
                    hit.needs = needs;
                    changed += 1;
                }
            } else {
                half.push(TodoItem {
                    content: content.to_string(),
                    status: *status,
                    by: by.clone(),
                    // A condition is the OPERATOR's own act - a job-conditioned row fires on a
                    // clock the parent does not own, and `[p]`/`postponed` is the operator's own
                    // state besides. A parent's row is plain work, asked for now.
                    when: None,
                    // Its edges are the parent's to write: a plan handed to a child carries the
                    // order too, which is why a child's board has a DAG at all.
                    needs: needs.clone(),
                    priority: None,
                    raised_by: None,
                });
                changed += 1;
            }
        }
        if changed > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        Ok(changed)
    }

    /// A driving head's write: an upsert of its own rows, which then take the order `rows`
    /// names, with rows it left out after them. Other authors' rows keep their places. Answers
    /// how many rows changed and whether the order moved.
    pub fn upsert_driver(
        &self,
        rows: &[(String, TodoStatus)],
        by: &TodoBy,
    ) -> Result<(usize, bool), String> {
        if rows.iter().any(|(c, _)| c.trim().is_empty()) {
            return Err("a row needs words: one of these is empty".into());
        }
        let rows: Vec<(String, TodoStatus, Vec<TodoNeed>)> = rows
            .iter()
            .map(|(c, s)| (c.clone(), *s, Vec::new()))
            .collect();
        let mut half = self.parent.lock().unwrap_or_else(|e| e.into_inner());
        check_rows(&half, &rows)?;
        let mut changed = 0usize;
        for (content, status, _) in &rows {
            let want = content.trim();
            match half
                .iter_mut()
                .find(|t| t.by == *by && t.content.trim() == want)
            {
                Some(hit) if hit.status != *status => {
                    hit.status = *status;
                    changed += 1;
                }
                Some(_) => {}
                None => {
                    half.push(TodoItem {
                        content: want.to_string(),
                        status: *status,
                        by: by.clone(),
                        when: None,
                        needs: Vec::new(),
                        priority: None,
                        raised_by: None,
                    });
                    changed += 1;
                }
            }
        }
        let slots: Vec<usize> = (0..half.len()).filter(|&i| half[i].by == *by).collect();
        let mut mine: Vec<TodoItem> = slots.iter().map(|&i| half[i].clone()).collect();
        let rank = |t: &TodoItem| {
            rows.iter()
                .position(|(c, _, _)| c.trim() == t.content.trim())
                .unwrap_or(usize::MAX)
        };
        mine.sort_by_key(rank);
        let mut reordered = false;
        for (&i, row) in slots.iter().zip(mine) {
            if half[i].content != row.content {
                reordered = true;
            }
            half[i] = row;
        }
        if changed > 0 || reordered {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        Ok((changed, reordered))
    }

    /// The model's own rows, as an upsert that never deletes: a matched row moves its state and
    /// its edges, a new text is appended, and a row left out stays where it was. A status the
    /// model cannot spell is the operator's and survives unless the row is completed.
    pub fn upsert_model(&self, rows: &[(String, TodoStatus, Vec<TodoNeed>)]) -> usize {
        self.write(&Changes {
            list: Some(rows),
            ..Changes::default()
        })
        .map_or(0, |moved| moved.list)
    }

    /// The model's own half alone - what a call STARTED with, which is what lets the tool name
    /// the rows that call left out (and so did not remove).
    pub fn model_snapshot(&self) -> Vec<TodoItem> {
        self.todos.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Clear the condition a row has been reported with, so a daemon that comes back reads the
    /// row as ordinary open work: a condition that never stops firing is indistinguishable from
    /// one that never fired. Only the condition moves.
    pub fn consume_conditions(&self, handles: &[String]) -> u64 {
        let mut half = self.operator.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = 0u64;
        for row in half.iter_mut() {
            let due = matches!(&row.when, Some(TodoCondition::Job { handle })
                if handles.iter().any(|h| h == handle));
            if due {
                row.when = None;
                n += 1;
            }
        }
        if n > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        n
    }

    /// Take every `job` need off the open rows whose job `ended` says is over, on all four
    /// halves. `ended` returns the note's words for a handle that is no longer running and `None`
    /// for one that still is, or whose ending the model has not digested yet.
    pub fn resolve_job_waits(
        &self,
        mut ended: impl FnMut(&str) -> Option<String>,
    ) -> Vec<ResolvedWait> {
        self.resolve_waits(
            |need| match need {
                TodoNeed::Job { handle } => ended(handle),
                _ => None,
            },
            |_| None,
        )
    }

    /// Take every job, child, pid and monitor need `ended` says is over off the open rows, and in
    /// the SAME write move each row a resolved edge closes to the state `close` gives it.
    ///
    /// The removal IS the compare-and-set: a need that is gone is not resolved again, so one ending
    /// is one note and one wake. The close rides the same write so a crash cannot leave the edge
    /// off and the row open; one version bump at the end is what the harness announces.
    pub fn resolve_waits(
        &self,
        mut ended: impl FnMut(&TodoNeed) -> Option<String>,
        mut close: impl FnMut(&ResolvedWait) -> Option<TodoStatus>,
    ) -> Vec<ResolvedWait> {
        let mut asked: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut out: Vec<ResolvedWait> = Vec::new();
        // ALL FOUR halves are held for the whole pass, in `write`'s order, and the close below
        // happens inside the same hold: an edge taken off and a row closed are one state, so a
        // reader can never catch the row freed and still `in_progress` with nothing waiting on it.
        // The closures are the callers' and they decide, they do not touch this board.
        let mut halves = [
            self.queue.lock().unwrap_or_else(|e| e.into_inner()),
            self.todos.lock().unwrap_or_else(|e| e.into_inner()),
            self.parent.lock().unwrap_or_else(|e| e.into_inner()),
            self.operator.lock().unwrap_or_else(|e| e.into_inner()),
        ];
        for rows in halves.iter_mut() {
            for row in rows.iter_mut() {
                if matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled) {
                    continue;
                }
                let content = row.content.clone();
                row.needs.retain(|need| {
                    let Some(handle) = need_key(need) else {
                        return true;
                    };
                    let said = asked
                        .entry(handle.clone())
                        .or_insert_with(|| ended(need))
                        .clone();
                    let Some(said) = said else {
                        return true;
                    };
                    match out.iter_mut().find(|r| r.handle == handle) {
                        Some(r) => r.rows.push(content.clone()),
                        None => out.push(ResolvedWait {
                            handle,
                            said,
                            rows: vec![content.clone()],
                        }),
                    }
                    false
                });
            }
        }
        if out.is_empty() {
            return out;
        }
        // The rows those edges closed, on the model's half, still inside this one call: the version
        // below is the publish, so a reader never sees the freed row in its old state.
        let mut closing: Vec<(String, TodoStatus)> = Vec::new();
        for r in &out {
            let Some(status) = close(r) else {
                continue;
            };
            for content in &r.rows {
                closing.push((content.clone(), status));
            }
        }
        if !closing.is_empty() {
            // `halves[1]` is the model's half, still held: the close is the same hold as the edge's
            // removal, which is what makes "the edge came off and the row closed" one state.
            let mine = &mut halves[1];
            for (content, status) in closing {
                if let Some(row) = mine.iter_mut().find(|t| t.content.trim() == content.trim())
                    && row.status != status
                {
                    row.status = status;
                }
            }
        }
        drop(halves);
        self.version.fetch_add(1, Ordering::SeqCst);
        out
    }

    /// The list as it stands: the union of all four halves, and the one getter everything
    /// downstream reads. The queue's rows come first, so a session working the queue cannot bury
    /// a review under a plan of its own, then the model's, then what it was told.
    pub fn snapshot(&self) -> Vec<TodoItem> {
        // All four halves at ONE hold, in `write`'s order: a call that moves rows on two halves
        // must not be readable half-moved, which is what taking the locks one at a time can show.
        let halves = [
            self.queue.lock().unwrap_or_else(|e| e.into_inner()),
            self.todos.lock().unwrap_or_else(|e| e.into_inner()),
            self.parent.lock().unwrap_or_else(|e| e.into_inner()),
            self.operator.lock().unwrap_or_else(|e| e.into_inner()),
        ];
        let mut out = Vec::new();
        for rows in halves.iter() {
            out.extend(rows.iter().cloned());
        }
        out
    }

    /// How many writes have landed. A version rather than a dirty flag: two rapid writes that
    /// both need persisting are not lost the way a boolean cleared early loses them.
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }
}

/// How an ask ended, as A's pass applies it: the outcome, and the one spelling every row and every
/// notice uses for it. Its words become the row's `TodoNeed::Answered` reply, so a settled row says
/// which of the four endings it met without a second field to keep in step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskSettle {
    /// The peer answered, with these words.
    Answered(String),
    /// The peer will not answer, and said why.
    Declined(String),
    /// The peer's session was deleted - shut down for good. The only `DOWN`: a daemon that exited
    /// is a restart the operator owes, and it settles nothing.
    Down,
    /// Taken back, by `by`: the asker itself, or the operator.
    Withdrawn(String),
}

impl AskSettle {
    /// The sentence the settled row carries, in the words the design spells - *"`serenedb` answered:
    /// 5433"*. `of` is the peer's handle, which is what a reader needs to know who spoke.
    pub fn reply(&self, of: &str) -> String {
        match self {
            AskSettle::Answered(text) => format!("`{of}` answered: {text}"),
            AskSettle::Declined(text) => format!("`{of}` declined: {text}"),
            AskSettle::Down => format!(
                "`{of}` was shut down for good (its session was deleted) - no answer will arrive"
            ),
            AskSettle::Withdrawn(by) => format!("the ask was withdrawn by {by}"),
        }
    }
}

impl TodoBoard {
    /// Apply a settled ask to every row carrying it: the `Ask` edge becomes [`TodoNeed::Answered`]
    /// in place, with the settle's words and the ask's id. Every half is read, since the pass does
    /// not know who asked. Returns rows moved; zero on a repeat makes the room pass idempotent.
    pub fn settle_ask(&self, ask: u64, settle: &AskSettle) -> usize {
        let mut moved = 0usize;
        for half in [&self.todos, &self.operator, &self.parent, &self.queue] {
            let mut half = half.lock().unwrap_or_else(|e| e.into_inner());
            for row in half.iter_mut() {
                for need in row.needs.iter_mut() {
                    let TodoNeed::Ask {
                        ask: id,
                        of,
                        question,
                        ..
                    } = need
                    else {
                        continue;
                    };
                    if *id != ask {
                        continue;
                    }
                    let reply = settle.reply(of);
                    *need = TodoNeed::Answered {
                        question: question.clone(),
                        reply,
                        ask: Some(ask),
                    };
                    moved += 1;
                }
            }
        }
        if moved > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        moved
    }

    /// What the last read of a decision document said, written into every `decision` edge that waits
    /// on it, in place: the row shows how far the vetting has got while it waits. `line` is asked
    /// once per edge and answers the line to show, or `None` for nothing to say.
    ///
    /// This NEVER frees an edge - only a verdict does, in the wait sweep - and a row restated
    /// without the line keeps it (`keep_answers`), so a sweep writing decoration cannot undo a wait
    /// and a model restating its plan cannot lose one. Returns how many edges moved.
    pub fn note_decision_reads(&self, mut line: impl FnMut(&TodoNeed) -> Option<String>) -> usize {
        let mut moved = 0usize;
        for half in [&self.todos, &self.operator, &self.parent, &self.queue] {
            let mut half = half.lock().unwrap_or_else(|e| e.into_inner());
            for row in half.iter_mut() {
                // A finished row keeps whatever the last read said of it; rewriting it would move
                // the board for a row nobody is waiting on.
                if matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled) {
                    continue;
                }
                for need in row.needs.iter_mut() {
                    if !matches!(need, TodoNeed::Decision { .. }) {
                        continue;
                    }
                    // Asked on a shared borrow first: the line is what the WAIT is, not what the
                    // edge holds, so the write below cannot feed on itself.
                    let said = line(need);
                    let TodoNeed::Decision { progress, .. } = need else {
                        continue;
                    };
                    if *progress != said {
                        *progress = said;
                        moved += 1;
                    }
                }
            }
        }
        if moved > 0 {
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        moved
    }
}

/// The reply the operator gave to this question on this row, if they have answered it.
fn answered_reply<'a>(row: &'a TodoItem, question: &str) -> Option<&'a str> {
    row.needs.iter().find_map(|n| match n {
        TodoNeed::Answered {
            question: q, reply, ..
        } if q.trim() == question.trim() => Some(reply.as_str()),
        _ => None,
    })
}

/// A restated row's edges, keeping the operator's answers and the room's asks: a restatement
/// that leaves either out does not take it off. A question already answered on this row is
/// dropped rather than asked again.
fn keep_answers(had: &[TodoNeed], sent: &[TodoNeed]) -> Vec<TodoNeed> {
    let kept: Vec<&TodoNeed> = had
        .iter()
        .filter(|n| matches!(n, TodoNeed::Answered { .. } | TodoNeed::Ask { .. }))
        .collect();
    let answered = |question: &str| {
        kept.iter().any(
            |n| matches!(n, TodoNeed::Answered { question: q, .. } if q.trim() == question.trim()),
        )
    };
    let mut out: Vec<TodoNeed> = sent
        .iter()
        .filter(|n| match n {
            TodoNeed::Operator { question, .. } => !answered(question),
            TodoNeed::Answered { .. } => false,
            // An ask is made by `wait_on`, which is the only door that talks to the room: one the
            // plan spells is not carried, and the row's own is put back below with its id.
            TodoNeed::Ask { .. } => false,
            _ => true,
        })
        .map(|n| match n {
            // Restating the same external wait is not attaching it again: its window keeps the
            // stamp it had, or a model restating the list every turn would never be asked.
            TodoNeed::External { what, .. } => {
                let had_since = had.iter().find_map(|h| match h {
                    TodoNeed::External {
                        what: w,
                        since_ms: Some(since),
                    } if w.trim() == what.trim() => Some(*since),
                    _ => None,
                });
                match had_since {
                    Some(since) => TodoNeed::External {
                        what: what.clone(),
                        since_ms: Some(since),
                    },
                    None => n.clone(),
                }
            }
            // And the same for a decision wait's progress line: what the last read of the document
            // said is the sweep's word on the row, not something a restatement of the plan can
            // un-write.
            TodoNeed::Decision { progress: None, .. } => {
                match had.iter().find(|h| decisions::same_wait(h, n)) {
                    Some(TodoNeed::Decision {
                        progress: Some(seen),
                        ..
                    }) => {
                        let mut kept = n.clone();
                        if let TodoNeed::Decision { progress, .. } = &mut kept {
                            *progress = Some(seen.clone());
                        }
                        kept
                    }
                    _ => n.clone(),
                }
            }
            other => other.clone(),
        })
        .collect();
    out.extend(kept.into_iter().cloned());
    out
}

/// A row's question, found - the half of [`TodoBoard::answer_operator`] that says whether
/// there is anything to answer, with the row's options so the answer can be checked against them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorAsk {
    pub content: String,
    pub question: String,
    pub options: Vec<String>,
}

impl TodoBoard {
    /// The question this row waits on the operator for, by the row's words and the question's, or
    /// why there is none. Every half the operator can be asked from: the model's, the operator's
    /// own, and a parent's.
    pub fn operator_ask(&self, content: &str, question: &str) -> Result<OperatorAsk, String> {
        let want = content.trim();
        let halves = [&self.todos, &self.operator, &self.parent];
        let mut found_row = false;
        for half in halves {
            let half = half.lock().unwrap_or_else(|e| e.into_inner());
            for row in half.iter().filter(|t| t.content.trim() == want) {
                found_row = true;
                for need in &row.needs {
                    if let TodoNeed::Operator {
                        question: q,
                        options,
                    } = need
                        && q.trim() == question.trim()
                    {
                        return Ok(OperatorAsk {
                            content: row.content.clone(),
                            question: q.clone(),
                            options: options.clone(),
                        });
                    }
                }
                if let Some(reply) = answered_reply(row, question) {
                    return Err(format!(
                        "that question on `{want}` was already answered: {reply}"
                    ));
                }
            }
        }
        Err(if found_row {
            format!(
                "`{want}` is not waiting on that question any more — the model may have worked it \
                 out and taken the wait off, or asked a different one"
            )
        } else {
            format!("no row on the board says `{want}` any more")
        })
    }

    /// Put the operator's answer on the row: the question's edge is replaced in place by
    /// [`TodoNeed::Answered`], and nothing else about the row moves. The version is bumped, so
    /// the harness persists and announces the board at its next flush.
    pub fn answer_operator(
        &self,
        content: &str,
        question: &str,
        reply: &str,
    ) -> Result<(), String> {
        let want = content.trim();
        for half in [&self.todos, &self.operator, &self.parent] {
            let mut half = half.lock().unwrap_or_else(|e| e.into_inner());
            for row in half.iter_mut().filter(|t| t.content.trim() == want) {
                if let Some(i) = row.needs.iter().position(|n| {
                    matches!(n, TodoNeed::Operator { question: q, .. } if q.trim() == question.trim())
                }) {
                    row.needs[i] = TodoNeed::Answered {
                        question: question.trim().to_string(),
                        reply: reply.to_string(),
                        // The operator is not an ask: the room's own id is what a peer's reply
                        // carries, and this door is theirs alone.
                        ask: None,
                    };
                    drop(half);
                    self.version.fetch_add(1, Ordering::SeqCst);
                    return Ok(());
                }
            }
        }
        self.operator_ask(content, question).map(|_| ())
    }
}

/// A wait [`TodoBoard::resolve_waits`] took off the board: what was waited on, how it ended in
/// the note's words, and the rows that waited on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWait {
    pub handle: String,
    pub said: String,
    pub rows: Vec<String>,
}

/// The name a liveness wait is resolved and noted under, one per waited-on thing. Row, room,
/// operator and outside edges are not liveness waits and have none.
fn need_key(need: &TodoNeed) -> Option<String> {
    match need {
        TodoNeed::Job { handle } => Some(handle.clone()),
        TodoNeed::Child { id } => Some(id.clone()),
        TodoNeed::Pid { pid, start } => Some(format!("pid {pid}:{start}")),
        TodoNeed::Monitor { name } => Some(format!("monitor {name}")),
        // A row of another board: one read of that board answers every edge on it, so the key is
        // the seat and the row together.
        TodoNeed::Todo { seat, content } => Some(format!("todo {seat}:{content}")),
        // A merge-queue row: one read of the store answers every edge on it, so the key is its id.
        TodoNeed::Queue { id } => Some(format!("queue {id}")),
        TodoNeed::Placement { id, .. } => Some(format!("placement {id}")),
        // The operator's decision on a page: one read of one document answers every edge on it, so
        // the key is the artifact, the document and what the wait wants - and never the progress
        // line, which the sweep rewrites as verdicts land.
        TodoNeed::Decision { .. } => Some(format!(
            "decision {}",
            decisions::Want::from_need(need).map_or_else(
                || "?".to_string(),
                |(artifact, doc, want)| match want {
                    decisions::Want::Key(k) => format!("{artifact}/{doc}/{k}"),
                    decisions::Want::Keys(ks) => format!("{artifact}/{doc}/{}", ks.join("+")),
                    decisions::Want::Group(g) => format!("{artifact}/{doc}/group:{g}"),
                },
            )
        )),
        _ => None,
    }
}

/// How a job a row waited on ended, as the note says it. `state` is the job table's word
/// (`exited 0`, `killed by job_kill`), `None` for a job the table no longer holds: a non-zero exit
/// is called failed, and a job a restart cut off is said as that rather than as its own ending.
pub fn job_ended_words(handle: &str, state: Option<&str>, at: Option<&str>) -> String {
    let at = at.map(|at| format!(" at {at}")).unwrap_or_default();
    let Some(state) = state else {
        return format!(
            "{handle} is not in this session's job table{at}, so its result is unavailable"
        );
    };
    // The word a restart writes when it cut a job off: no process ever reported it and none will,
    // so it is not an ending with a result to read.
    if state == letibot_tokencore::store::LOST_AT_RESTART {
        return format!("{handle} was lost at the restart and will not report{at}");
    }
    let how = match state.strip_prefix("exited ").map(str::trim) {
        Some("0") => "exit 0".to_string(),
        Some(code) => format!("exit {code}, failed"),
        None => state.to_string(),
    };
    format!("{handle} ended ({how}){at}")
}

/// The one-time note for waits [`TodoBoard::resolve_job_waits`] took off: one line per job,
/// naming the rows that are no longer waiting on it.
pub fn resolved_waits_note(resolved: &[ResolvedWait]) -> String {
    resolved
        .iter()
        .map(|r| {
            let rows: Vec<String> = r.rows.iter().map(|c| format!("`{}`", c.trim())).collect();
            format!(
                "[todo] {} - no longer a wait of {}.",
                r.said,
                rows.join(", ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One `wait_on` entry, as the board applies it - see [`TodoBoard::set_waits`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wait {
    /// Wait on this - a [`TodoNeed::Job`] or a [`TodoNeed::Child`], already resolved to the full
    /// handle by the caller. Attaching one the row already has is not a change.
    On(TodoNeed),
    /// Take the row's job, child, monitor, operator, ask and outside waits off, and leave its row
    /// edges and its answers where they are.
    Detach,
}

/// One `wait_on` argument, parsed and checked but not yet written: the edges, the asks the ROOM has
/// not been given yet, and the two lists of things the reply has to say about them.
pub struct Waits {
    pub plan: Vec<(String, Wait)>,
    /// The asks this call makes - the only part of a `wait_on` that leaves this session, and the
    /// reason [`TodoWriteTool::post_asks`] runs AFTER the board write rather than inside the parse.
    pub pending: Vec<PendingAsk>,
    pub steered: Vec<String>,
    pub room_said: Vec<String>,
    /// Jobs a wait was asked on that had already ended: no edge is written for them, and the
    /// reply says so with what they ended as.
    pub ended: Vec<String>,
}

/// A question this call asks another session, resolved to the row it goes on but not yet asked: the
/// room's id is what the edge records, and an id is only had by asking, so the edge cannot ride the
/// board write that carries the call's rows and states. See [`TodoWriteTool::post_asks`].
pub struct PendingAsk {
    /// The row the edge goes on, as the call quoted it.
    pub content: String,
    /// The seat asked, by the id the room resolves.
    pub of: String,
    /// The room the call named, if it named one; the room chooses otherwise, as `say` does.
    pub room: Option<String>,
    /// The question, in the model's own words.
    pub question: String,
    /// An `external` that names a room seat becomes this ask, and the reply says so: the prefix of
    /// that sentence, the room's id and room appended when the ask is made.
    pub because: Option<String>,
    /// And what the row waits on if the room will not take it - an `external` degrades to the words
    /// it was given, while a plain `ask` is the call's refusal.
    pub or_external: Option<String>,
}

/// One `todo_write` call's whole demand on the board, as [`TodoBoard::write`] takes it: the rows it
/// restates, the two halves' state moves, and the waits it attaches. The empty value is a call that
/// names nothing, so a door that only moves one of the three says so by leaving the rest default.
#[derive(Default)]
pub struct Changes<'a> {
    /// `todos`: rows to add or restate on the model's own half.
    pub list: Option<&'a [(String, TodoStatus, Vec<TodoNeed>)]>,
    /// `update`: state moves on the model's rows.
    pub mine: &'a [(String, TodoStatus)],
    /// `operator`: state moves on the operator's rows.
    pub theirs: &'a [(String, TodoStatus)],
    /// `wait_on`: edges to put on rows of either half, or to take off.
    pub waits: &'a [(String, Wait)],
    /// Model rows a whole list reworded, `(old, new)`: renamed in place before the list lands.
    pub renames: &'a [(String, String)],
}

/// What one [`TodoBoard::write`] moved, by part - so a reply can name each half of a call without
/// the board answering twice.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub list: usize,
    pub mine: usize,
    pub theirs: usize,
    pub waits_mine: usize,
    pub waits_theirs: usize,
}

impl Moved {
    /// Whether anything at all moved - the one test the version is bumped on, so a call that
    /// changed nothing is not an announcement.
    pub fn any(&self) -> bool {
        self.list + self.mine + self.theirs + self.waits_mine + self.waits_theirs > 0
    }
}

/// One quote, resolved against one half of the board, and the house rule for a name: exactly
/// one row is the answer, none is refused with the rows that half does hold, and two or more are
/// refused with every candidate named. A guess here would move a row nobody meant.
fn resolve(half: &[TodoItem], asked: &str, whose: &str) -> Result<usize, String> {
    let want = asked.trim();
    let hits: Vec<usize> = half
        .iter()
        .enumerate()
        .filter(|(_, t)| t.content.trim() == want)
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] if half.is_empty() => Err(format!(
            "no row of {whose} says `{want}` — there are none of them at all, so there is nothing to \
             move. `todos` adds rows; `update` and `operator` move the ones already on the board."
        )),
        [] => {
            let have = some_rows(
                half.iter().enumerate().map(|(i, t)| {
                    (
                        format!("{}. ", i + 1),
                        t.content.as_str(),
                        t.status != TodoStatus::Completed,
                    )
                }),
                want,
                8,
            );
            Err(format!(
                "no row of {whose} says `{want}`. {whose} rows are: {have}"
            ))
        }
        many => {
            let which: Vec<String> = many
                .iter()
                .map(|i| format!("row {} `{}`", i + 1, half[*i].content))
                .collect();
            Err(format!(
                "`{want}` is {} of {whose} rows — {} — so which one changes is not something this \
                 can know. Quote the one you mean exactly, or say in your reply which you left and \
                 why.",
                many.len(),
                which.join(", ")
            ))
        }
    }
}

/// Resolve a whole list of `{content, status}` quotes against one half, or refuse the call.
fn resolve_plan(
    half: &[TodoItem],
    updates: &[(String, TodoStatus)],
    whose: &str,
) -> Result<Vec<(usize, TodoStatus)>, String> {
    let mut plan = Vec::with_capacity(updates.len());
    for (asked, status) in updates {
        plan.push((resolve(half, asked, whose)?, *status));
    }
    Ok(plan)
}

/// Apply a resolved plan to one half. Returns how many rows actually CHANGED - a status set to what
/// it already said is not a move, which is what keeps a re-stated plan from being announced.
fn apply_states(half: &mut [TodoItem], plan: Vec<(usize, TodoStatus)>) -> usize {
    let mut changed = 0usize;
    for (at, status) in plan {
        if half[at].status != status {
            half[at].status = status;
            changed += 1;
        }
    }
    changed
}

/// A reworded row keeps its place: each `(old, new)` changes the words of the one model row that
/// says `old`. Answers how many rows were renamed.
fn rename_in(half: &mut [TodoItem], renames: &[(String, String)]) -> usize {
    let mut changed = 0usize;
    for (old, new) in renames {
        if let Some(hit) = half.iter_mut().find(|t| t.content.trim() == old.trim()) {
            hit.content = new.clone();
            changed += 1;
        }
    }
    changed
}

/// The `todos` upsert on one half: a matched row moves its state and its edges, a new text is
/// appended, a row left out stays. Answers how many rows moved.
fn upsert_into(half: &mut Vec<TodoItem>, rows: &[(String, TodoStatus, Vec<TodoNeed>)]) -> usize {
    let mut changed = 0usize;
    for (content, status, needs) in rows {
        let want = content.trim();
        if let Some(hit) = half.iter_mut().find(|t| t.content.trim() == want) {
            // The operator's word survives unless the model ANSWERED the row.
            let kept = hit.status != *status
                && !matches!(status, TodoStatus::Completed)
                && matches!(hit.status, TodoStatus::Postponed | TodoStatus::Cancelled);
            let wanted = if kept { hit.status } else { *status };
            let needs = keep_answers(&hit.needs, needs);
            if hit.status != wanted || hit.needs != needs {
                hit.status = wanted;
                hit.needs = needs;
                changed += 1;
            }
        } else {
            half.push(TodoItem {
                content: content.clone(),
                status: *status,
                by: TodoBy::Model,
                // A condition is the OPERATOR's own act and this tool has no `when` field:
                // a job-conditioned row fires on a clock the model does not own. See
                // `TodoItem::when`.
                when: None,
                // But its EDGES are the model's to write, and the whole list is the whole of
                // what it is saying about them: a row restated is restated, edges included.
                needs: needs.clone(),
                priority: None,
                raised_by: None,
            });
            changed += 1;
        }
    }
    changed
}

/// The open work as a priority queue: `in_progress` first, then `pending`, and within a band the
/// list's own order. Completed and cancelled rows are not work, so they are not in it. This is
/// the order, not the answer - which of these rows can start is the graph's question.
pub fn open_priority(todos: &[TodoItem]) -> Vec<&TodoItem> {
    let mut open: Vec<&TodoItem> = todos
        .iter()
        // A cancelled row is not work at all: the operator struck it off, and the row survives
        // only as history. Postponed is work still owed and stays in the queue.
        .filter(|t| !matches!(t.status, TodoStatus::Completed | TodoStatus::Cancelled))
        .collect();
    open.sort_by_key(|t| match t.status {
        TodoStatus::InProgress => 0,
        _ => 1,
    });
    open
}

/// How long a row that waits on a live child stays silent after the child last visibly worked,
/// before the check starts steering its parent at it. Measured from its last event, not its
/// start: an hour-long child that is still moving is not a plan to fix.
pub const CHILD_ROOM_TO_BREATHE: Duration = Duration::from_secs(30 * 60);

/// How long since the child last visibly worked; a child that has shown nothing yet counts from
/// its start.
fn since_it_worked(child: &RunningChild) -> Duration {
    child.quiet_for.unwrap_or(child.age)
}

/// A child the check stays silent about: it worked within its room to breathe.
pub fn has_room_to_breathe(child: &RunningChild) -> bool {
    since_it_worked(child) < CHILD_ROOM_TO_BREATHE
}

/// How long a child may show nothing before the notice stops calling it working. It decides
/// only which sentence is said, never whether the check speaks. A child inside one long tool call
/// publishes nothing while it runs, so the evidence is printed beside the sentence.
pub const CHILD_QUIET_ENOUGH_TO_LOOK: Duration = Duration::from_secs(2 * 60);

/// A child this daemon is running, as the daemon can see it. The age is what the room to
/// breathe is measured against; the rest is what the check says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunningChild {
    /// How long ago the daemon opened this child's session.
    pub age: Duration,
    /// How long since anything last happened in it - the timestamp of the last event on the
    /// child's OWN log, or `None` for a child that has published nothing at all yet.
    pub quiet_for: Option<Duration>,
    /// Whether a turn is in flight in it at this instant, read from the daemon's own record of the
    /// turn rather than `SessionStatus::running`, which is the round's flag and so reads false
    /// through a round's tool calls. Not a verdict: see [`ChildDoing`].
    pub working: bool,
    /// Why the reader cannot say what this child is doing - a daemon from a NEWER build, or
    /// frames this build could not read. `None` is a child read clearly; `Some` is never *ended*.
    /// A daemon from an OLDER build is not here: everything it sends is read ([`Self::older_daemon`]).
    pub unknown: Option<&'static str>,
    /// The daemon's protocol number and this reader's, when the daemon is from an OLDER build - the
    /// skew a deploy leaves until the session restarts. A note on a whole reading and never a gap
    /// in one: the verdict is the evidence's ([`child_doing`]) and this is said beside it
    /// ([`older_daemon_said`]). `None` for a daemon of this build or newer, and for every child
    /// this daemon runs itself.
    pub older_daemon: Option<(u32, u32)>,
}

/// What the daemon knows about the children a plan waits on: a fact no board can hold, so the
/// caller takes a snapshot and passes it. A child that is not in here is not running, which is an
/// answer rather than a gap - a daemon that restarted has no children left.
#[derive(Debug, Clone, Default)]
pub struct ChildSessions {
    live: BTreeMap<String, RunningChild>,
}

impl ChildSessions {
    /// Nothing running - a reading with no daemon behind it, and the honest one for every board
    /// whose rows wait on rows.
    pub fn none() -> Self {
        Self::default()
    }

    /// A child that is running HERE, with what the daemon can see about it. A builder, so a
    /// caller states its whole snapshot in one expression and a test states one case per line.
    pub fn running(mut self, id: impl Into<String>, child: RunningChild) -> Self {
        self.live.insert(id.into(), child);
        self
    }

    /// How long this child has been running, or `None` when it is not running here - the one
    /// read [`unmet_needs`] and the check's narrowing both take.
    pub fn child(&self, id: &str) -> Option<&RunningChild> {
        self.live.get(id)
    }
}

/// What the daemon knows about the jobs a plan waits on, handed in beside [`ChildSessions`].
/// Liveness is the whole of it, since a job's settlement already reaches the model as a turn; a
/// handle that is not here is not running, so its edge is met.
#[derive(Debug, Clone, Default)]
pub struct RunningJobs {
    live: BTreeSet<String>,
    /// Monitors still watching, by name - what a `monitor` need waits on (`TodoNeed::Monitor`).
    watching: BTreeSet<String>,
    subagents: BTreeSet<String>,
    /// What each one is about, by handle: a job's slug and command, a child's prompt. Read only
    /// by [`RunningJobs::likeliest_wait`], so the check's offer names the job a row is LIKE rather
    /// than the first handle in the table.
    about: BTreeMap<String, String>,
    /// Jobs and children that have ENDED and whose completion the model has not yet digested,
    /// by handle (or child id), each with how long is left before the backstop releases it. See
    /// [`RunningJobs::digesting`].
    digesting: BTreeMap<String, Duration>,
    /// The PACKAGE each job belongs to, where the board reading this is not the job's owner: a
    /// seat's board is `cc@x` and `j83509` runs inside `K1`. See [`RunningJobs::of_package`].
    owners: BTreeMap<String, String>,
    /// The processes this host still has, as `(pid, /proc/<pid>/stat starttime)`: what a
    /// [`TodoNeed::Pid`] edge resolves against. See [`RunningJobs::pid`].
    pids: BTreeSet<(u32, u64)>,
    /// Whether a job this reading does NOT list may still be running. A seat whose head skipped
    /// frames cannot say - the skipped frames include the job list - and an absence of a handle
    /// is not an ending there.
    uncertain: bool,
    /// The wall clock this reading is taken at, in ms; `None` reads the system clock. An
    /// `external` wait's quiet window is measured against it, and a test pins it.
    now_ms: Option<u64>,
}

impl RunningJobs {
    /// Nothing running - a reading with no daemon behind it, and the honest one for every board
    /// whose rows wait on rows.
    pub fn none() -> Self {
        Self::default()
    }

    /// A job that is running HERE, by the handle `bash background: true` and `job_list` print.
    /// A builder, so a caller states its whole snapshot in one expression and a test states one
    /// case per line.
    pub fn running(mut self, handle: impl Into<String>) -> Self {
        self.live.insert(handle.into());
        self
    }

    /// Whether this handle is running here - the one read [`unmet_needs`] and the check's
    /// narrowing both take.
    pub fn is_running(&self, handle: &str) -> bool {
        self.live.contains(handle)
    }

    /// The same snapshot, saying that it cannot vouch for what it does not list: the reader is a
    /// seat whose head skipped frames it could not read, or reads a daemon from a newer build that
    /// may send some, so a handle missing from it may still be running. Unknown is running, and
    /// never ended. An older daemon's list is a list.
    pub fn uncertain(mut self) -> Self {
        self.uncertain = true;
        self
    }

    /// Whether a job this snapshot does not list may still be running - see [`Self::uncertain`].
    pub fn is_uncertain(&self) -> bool {
        self.uncertain
    }

    /// The same snapshot read at wall-clock `now_ms` rather than the system clock - the tests'
    /// fake clock for an `external` wait's window.
    pub fn at(mut self, now_ms: u64) -> Self {
        self.now_ms = Some(now_ms);
        self
    }

    /// The wall clock this snapshot reads, in ms.
    pub fn now_ms(&self) -> u64 {
        self.now_ms
            .unwrap_or_else(|| u64::try_from(crate::lifecycle::now_ms()).unwrap_or(0))
    }

    /// A job this board does not run but can only reach THROUGH its owner, by the owner's session
    /// id. [`Self::running`]'s builder, and the fact a seat's board has and a session's has not.
    pub fn of_package(mut self, handle: impl Into<String>, package: impl Into<String>) -> Self {
        self.owners.insert(handle.into(), package.into());
        self
    }

    /// Who is running this job when it is not this board's own - `None` for a job the board runs
    /// itself, which is every job a session's snapshot holds.
    pub fn owner(&self, handle: &str) -> Option<&str> {
        self.owners.get(handle).map(String::as_str)
    }

    /// A process this host still has, by pid and the start time `/proc/<pid>/stat` gave it - the
    /// pair that makes a pid edge exact. A builder, like [`Self::running`].
    pub fn pid(mut self, pid: u32, start: u64) -> Self {
        self.pids.insert((pid, start));
        self
    }

    /// Whether this exact process is still there. A `start` of zero is matched on the pid alone:
    /// the weaker answer, and the one an edge rewritten by hand can still carry.
    pub fn is_running_pid(&self, pid: u32, start: u64) -> bool {
        match start {
            0 => self.pids.iter().any(|(p, _)| *p == pid),
            start => self.pids.contains(&(pid, start)),
        }
    }

    /// A monitor that is still watching here, by its name - a builder, like [`Self::running`].
    pub fn watching(mut self, name: impl Into<String>) -> Self {
        self.watching.insert(name.into());
        self
    }

    /// Whether the monitor named `name` is still watching.
    pub fn is_watching(&self, name: &str) -> bool {
        self.watching.contains(name)
    }

    /// A job or child that has ended and whose completion the model has not digested yet, with how
    /// long is left before the backstop lets the check speak anyway. A fact, not a clock: the
    /// caller stops reporting it once the model has had a turn with the completion.
    pub fn digesting(mut self, handle: impl Into<String>, left: Duration) -> Self {
        self.digesting.insert(handle.into(), left);
        self
    }

    /// The same snapshot with no ending graced - for a reader that is a DELIVERY rather than a
    /// nag: a row's `when: job` firing is the news itself, like the completion it rides in with,
    /// and must not wait for the model to have digested it.
    pub fn without_grace(mut self) -> Self {
        self.digesting.clear();
        self
    }

    /// Whether this ended job or child is one the model has not digested yet - the read
    /// [`unmet_needs`] and [`waits_on_an_undigested_ending`] take.
    pub fn is_digesting(&self, handle: &str) -> bool {
        self.digesting.contains_key(handle)
    }

    /// A subagent THIS session spawned that is still running, by its full session id - what
    /// `wait_on` could name as a `child`. See the type's doc for why it is here.
    pub fn subagent(mut self, id: impl Into<String>) -> Self {
        self.subagents.insert(id.into());
        self
    }

    /// What a running job or child is about - a job's slug and command, a child's prompt - for
    /// [`RunningJobs::likeliest_wait`]. A handle with no description still counts as running; it
    /// just cannot be matched.
    pub fn about(mut self, handle: impl Into<String>, text: impl Into<String>) -> Self {
        self.about.insert(handle.into(), text.into());
        self
    }

    /// The running jobs and children, the one most like `row` first: the check's offer of
    /// `wait_on`. Each entry is `(field, handle, about, score)`, the score a cosine over terms
    /// weighed by a smoothed idf; ties keep jobs before children and handle order.
    pub fn likeliest_wait(&self, row: &str) -> Vec<(&'static str, &str, &str, f64)> {
        let candidates: Vec<(&'static str, &str)> = self
            .live
            .iter()
            .map(|h| ("job", h.as_str()))
            .chain(self.subagents.iter().map(|c| ("child", c.as_str())))
            .collect();
        let text = |h: &str| self.about.get(h).map(String::as_str).unwrap_or("");
        let docs: Vec<Vec<String>> = std::iter::once(crate::similarity::terms(row))
            .chain(
                candidates
                    .iter()
                    .map(|(_, h)| crate::similarity::terms(text(h))),
            )
            .collect();
        let scores = smoothed_cosines(&docs);
        let mut out: Vec<(&'static str, &str, &str, f64)> = candidates
            .iter()
            .zip(&scores)
            .map(|((kind, h), score)| (*kind, *h, text(h), *score))
            .collect();
        out.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
        out
    }

    pub fn something_to_wait_on(&self) -> Option<(&'static str, &str)> {
        self.live
            .iter()
            .next()
            .map(|h| ("job", h.as_str()))
            .or_else(|| {
                self.subagents
                    .iter()
                    .next()
                    .map(|id| ("child", id.as_str()))
            })
    }
}

/// The sentence a job's or subagent's start result ends with: attach the wait now, while the
/// handle is in hand. Said only when it can apply - `todo_write` seated and a row open.
pub fn attach_now(ctx: &InvokeCtx<'_>, field: &str, handle: &str) -> String {
    if !ctx.plan_open {
        return String::new();
    }
    format!(
        " If a todo row waits on this: `todo_write` {{\"wait_on\": [{{\"content\": \"<the row, \
         quoted exactly>\", \"{field}\": \"{handle}\"}}]}}."
    )
}

/// A job's or child's description cut to one clause for the check's line - the line is folded by
/// the head as one, so it cannot grow a paragraph per running job.
pub fn said_short(about: &str) -> String {
    let one: String = about.split_whitespace().collect::<Vec<_>>().join(" ");
    match one.chars().count() {
        0 => "no description".into(),
        n if n <= 80 => one,
        _ => format!("{}…", one.chars().take(79).collect::<String>()),
    }
}

/// Whether a row waits on a child still inside its room to breathe. Such a row is one the check
/// may not speak about at all - not asked about, and not listed as blocked - because the child is
/// out of the plan's hands. Any need of that shape makes the row quiet.
pub fn waits_on_a_child_with_room_to_breathe(row: &TodoItem, children: &ChildSessions) -> bool {
    row.needs.iter().any(|need| match need {
        TodoNeed::Child { id } => children.child(id).is_some_and(has_room_to_breathe),
        _ => false,
    })
}

/// Whether a row waits on a job that is still running. A job is silent for as long as it runs,
/// where a child is silent only while it is young: the daemon watches every job and submits its
/// settlement as a turn, so there is nothing to steer and no deadline of its own is needed.
pub fn waits_on_a_running_job(row: &TodoItem, jobs: &RunningJobs) -> bool {
    row.needs.iter().any(|need| match need {
        // On a snapshot that cannot vouch for its absences a handle it does not hold is a job it
        // cannot see, not a job that ended: the row stays quiet, and its other waits with it.
        TodoNeed::Job { handle } => jobs.is_running(handle) || jobs.is_uncertain(),
        // A process named by pid is the same silence: it ends when it ends, and no job table can
        // say so.
        TodoNeed::Pid { pid, start } => jobs.is_running_pid(*pid, *start),
        // A monitor still watching is the same silence: its firing wakes the session itself.
        TodoNeed::Monitor { name } => jobs.is_watching(name),
        _ => false,
    })
}

/// Whether a row waits on a room item the room is still working on. The fact is the row's own -
/// the daemon's room pass wrote it - so there is no clock and no snapshot to hand in.
pub fn waits_on_the_room(row: &TodoItem) -> bool {
    row.needs
        .iter()
        .any(|n| matches!(n, TodoNeed::Room { working: true, .. }))
}

/// Whether a row waits on a row of ANOTHER board - an external seat's, another session's. The edge
/// itself is the fact: the wait sweep takes it off the moment that board finishes the row, so while
/// it is there the check has nothing to say. The same rule `waits_on_the_room` keeps one door over.
pub fn waits_on_another_board(row: &TodoItem) -> bool {
    row.needs.iter().any(|n| matches!(n, TodoNeed::Todo { .. }))
}

/// Whether a row waits on the operator's decision as recorded on a PAGE - a vetting document, not
/// a card. The idle check keeps quiet about such a row: nothing the check can do writes a verdict,
/// and the page is re-read on its own by [`when_a_decision_is_read_again`].
pub fn waits_on_a_decision(row: &TodoItem) -> bool {
    row.needs
        .iter()
        .any(|n| matches!(n, TodoNeed::Decision { .. }))
}

/// How soon the daemon reads the decision documents this board waits on again, or None when no row
/// waits on one. Like the pid poll: the wait outlives the turn, so the timer cannot live in it.
pub fn when_a_decision_is_read_again(todos: &[TodoItem]) -> Option<Duration> {
    todos
        .iter()
        .any(waits_on_a_decision)
        .then_some(decisions::DECISION_POLL)
}

/// How long an `external` wait keeps the check quiet on its row, from when it was attached.
/// Nothing here can see such a wait end, so after this the row is asked about once - and then on
/// the doubling schedule of [`external_window_end`], not on the check's own ladder.
pub const EXTERNAL_QUIET: Duration = Duration::from_secs(2 * 60 * 60);

/// The re-ask schedule of an `external` wait, from when it was attached to `now_ms`: which window
/// the wait is in (1-based), when that window ENDS, and the last instant it has already CROSSED.
///
/// The first window is [`EXTERNAL_QUIET`] and each after is **twice** the one before (2 h, 6 h,
/// 14 h, 30 h). A pure function of the two times, so no "already asked" state is kept and a board
/// outliving its process does not ask again from the top. The ends saturate rather than wrap.
fn external_window_end(since_ms: u64, now_ms: u64) -> (u32, u64, u64) {
    let q = EXTERNAL_QUIET.as_millis() as u64;
    let elapsed = now_ms.saturating_sub(since_ms);
    // The k-th window ends at q·(2^k − 1): 2 h, 6 h, 14 h. Walk forward until one still holds,
    // remembering the last instant the wait has passed - which is the threshold its line says.
    let mut k: u32 = 1;
    let mut end = q;
    let mut crossed: u64 = 0;
    while elapsed >= end {
        crossed = end;
        let step = q.saturating_mul(1u64.checked_shl(k).unwrap_or(u64::MAX));
        let next = end.saturating_add(step);
        if next <= end {
            return (k, u64::MAX, since_ms.saturating_add(crossed));
        }
        end = next;
        k += 1;
        if k >= 64 {
            return (k, u64::MAX, since_ms.saturating_add(crossed));
        }
    }
    (
        k,
        since_ms.saturating_add(end),
        since_ms.saturating_add(crossed),
    )
}

/// The threshold an lapsed `external` wait has crossed, as the words its line says: the last re-ask
/// instant it has passed, so "over 2 h" at 3 h and "over 6 h" at 7 h. Stable across a window - which
/// is what lets the clock pace the re-ask by what it already said.
fn external_window_crossed(need: &TodoNeed, now_ms: u64) -> Duration {
    let TodoNeed::External {
        since_ms: Some(since),
        ..
    } = need
    else {
        return EXTERNAL_QUIET;
    };
    let (_, _, crossed) = external_window_end(*since, now_ms);
    Duration::from_millis(crossed.saturating_sub(*since))
}

/// How much of an `external` wait's quiet window is left at `now_ms`, or `None` when it is over.
/// A wait with no `since_ms` was written before the window existed and is past it.
fn external_quiet_left(need: &TodoNeed, now_ms: u64) -> Option<Duration> {
    let TodoNeed::External {
        since_ms: Some(since),
        ..
    } = need
    else {
        return None;
    };
    let end = since.saturating_add(EXTERNAL_QUIET.as_millis() as u64);
    (end > now_ms).then(|| Duration::from_millis(end - now_ms))
}

/// Whether a row waits on something outside this machine's bookkeeping and is still inside the
/// wait's quiet window. Past it the row is asked about, because nothing local would ever end it.
pub fn waits_on_something_external(row: &TodoItem, jobs: &RunningJobs) -> bool {
    let now = jobs.now_ms();
    row.needs
        .iter()
        .any(|n| external_quiet_left(n, now).is_some())
}

/// The options an `external` wait steered to the operator is given.
const STEERED_OPTIONS: [&str; 2] = ["go ahead", "hold"];

/// The fixed phrases that make an `external` wait the operator's. Matched lowercase and at a word
/// start, so `etcd-operator's release` is not one.
const OPERATOR_PHRASES: [&str; 3] = ["the operator", "operator's", "operator\u{2019}s"];

/// What an `external` wait's words name that letibot can track itself.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Named {
    /// A seat on the roster: the label the words carry, and the id a `to` and a wait take. They are
    /// two facts because a label is what a person writes and an id is what the room routes on.
    Seat {
        label: String,
        id: String,
    },
    Operator,
}

/// The first thing in `what` that is a roster label or an operator phrase, by position, or `None`
/// for a wait that is truly outside. Deterministic: whole-word matches only.
fn external_names(what: &str, roster: &[(String, String)]) -> Option<Named> {
    let mut first: Option<(usize, Named)> = None;
    let mut keep = |at: usize, named: Named| {
        if first.as_ref().is_none_or(|(was, _)| at < *was) {
            first = Some((at, named));
        }
    };
    for (label, id) in roster {
        // A two-letter name would match ordinary words.
        if label.chars().count() < 3 {
            continue;
        }
        if let Some(at) = word_at(what, label) {
            keep(
                at,
                Named::Seat {
                    label: label.clone(),
                    id: match id.is_empty() {
                        true => label.clone(),
                        false => id.clone(),
                    },
                },
            );
        }
    }
    let lower = what.to_lowercase();
    for phrase in OPERATOR_PHRASES {
        if let Some(at) = word_at(&lower, phrase) {
            keep(at, Named::Operator);
        }
    }
    first.map(|(_, named)| named)
}

/// Where `word` first occurs in `text` with no handle character on either side.
fn word_at(text: &str, word: &str) -> Option<usize> {
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '@' | '-' | '_');
    text.match_indices(word).map(|(at, _)| at).find(|&at| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(joins) && !after.is_some_and(joins)
    })
}

/// How often a row waiting on a process is read again: nothing reports a pid's exit, so the
/// process table is the only fact and the clock has to come back to it.
pub const PID_POLL: Duration = Duration::from_secs(60);

/// When to read a waited-on process again, or `None` when no open row waits on one still running.
pub fn when_a_waited_process_is_read_again(
    rows: &[TodoItem],
    jobs: &RunningJobs,
) -> Option<Duration> {
    rows.iter()
        .filter(|row| matches!(row.status, TodoStatus::Pending | TodoStatus::InProgress))
        .flat_map(|row| row.needs.iter())
        .any(|n| matches!(n, TodoNeed::Pid { pid, start } if jobs.is_running_pid(*pid, *start)))
        .then_some(PID_POLL)
}

/// When the next `external` re-ask among these rows falls due, or `None` when no open row waits on
/// one. The clock half of [`waits_on_something_external`].
///
/// It answers with the NEXT window's end ([`external_window_end`]): a lapsed wait is asked about
/// once and then left alone for twice as long again.
pub fn when_an_external_wait_is_reasked(rows: &[TodoItem], jobs: &RunningJobs) -> Option<Duration> {
    let now = jobs.now_ms();
    rows.iter()
        .filter(|row| matches!(row.status, TodoStatus::Pending | TodoStatus::InProgress))
        .flat_map(|row| row.needs.iter())
        .filter_map(|n| match n {
            TodoNeed::External {
                since_ms: Some(since),
                ..
            } => Some(*since),
            _ => None,
        })
        .map(|since| {
            let (_, end, _) = external_window_end(since, now);
            end.saturating_sub(now)
        })
        .min()
        // A second past the end, so a wake on a drifting clock does not land inside the window.
        .map(|left| Duration::from_millis(left) + Duration::from_secs(1))
}

/// When a wait that NAMES NO ROW on the board is asked about again: [`EXTERNAL_QUIET`], when any
/// open row carries one. It names nothing, so there is no stamp to double from; it gets the first
/// window flat rather than being re-said every pass.
pub fn when_a_wait_naming_nothing_is_reasked(
    rows: &[TodoItem],
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Option<Duration> {
    rows.iter()
        .filter(|row| matches!(row.status, TodoStatus::Pending | TodoStatus::InProgress))
        .any(|row| {
            unmet_needs(board, row, children, jobs)
                .into_iter()
                .any(|(_, fate)| matches!(fate, NeedFate::NoSuchRow))
        })
        .then_some(EXTERNAL_QUIET)
}

/// The room items a row is the pass's own record of - every item number its room edges name,
/// loud or quiet. `TodoBoard::set_room_rows` retires by this, which is what lets a board rebuilt
/// from a store still find the rows the pass wrote: the edge is on the row, so no memory is needed.
pub fn room_items(row: &TodoItem) -> Vec<u64> {
    row.needs
        .iter()
        .filter_map(|n| match n {
            TodoNeed::Room { item, .. } => Some(*item),
            _ => None,
        })
        .collect()
}

/// The asks a row is the pass's own record of - questions somebody else waits on this session to
/// answer. `TodoBoard::set_ask_rows` retires by this, for [`room_items`]'s reason.
pub fn owed_asks(row: &TodoItem) -> Vec<u64> {
    row.needs
        .iter()
        .filter_map(|n| match n {
            TodoNeed::Owed { ask } => Some(*ask),
            _ => None,
        })
        .collect()
}

/// Does this row carry ask `ask` on either side of it - waiting on an answer (`Ask`) or owing one
/// (`Owed`)? The one question the room pass asks before it settles a row or escalates one.
pub fn carries_ask(row: &TodoItem, ask: u64) -> bool {
    row.needs.iter().any(|n| match n {
        TodoNeed::Ask { ask: id, .. } => *id == ask,
        TodoNeed::Owed { ask: id } => *id == ask,
        _ => false,
    })
}

/// Whether a row waits on a job or child that has ended but whose completion the model has not
/// digested yet: the grace after a wait, so the check does not name a row whose answer is still
/// on its way in. What it guards is the fact, not a timer.
pub fn waits_on_an_undigested_ending(row: &TodoItem, jobs: &RunningJobs) -> bool {
    row.needs.iter().any(|need| match need {
        TodoNeed::Job { handle } => !jobs.is_running(handle) && jobs.is_digesting(handle),
        TodoNeed::Child { id } => jobs.is_digesting(id),
        _ => false,
    })
}

/// When the grace after an ending runs out on its own: the shortest backstop left among the
/// endings these rows wait on, or `None` when no row is in that state. Without it a model that
/// read the completion and went idle would leave the row quiet until somebody acted.
pub fn when_an_ending_is_digested(rows: &[TodoItem], jobs: &RunningJobs) -> Option<Duration> {
    rows.iter()
        .flat_map(|row| row.needs.iter())
        .filter_map(|need| match need {
            TodoNeed::Job { handle } if !jobs.is_running(handle) => {
                jobs.digesting.get(handle.as_str()).copied()
            }
            TodoNeed::Child { id } => jobs.digesting.get(id.as_str()).copied(),
            _ => None,
        })
        .filter(|left| !left.is_zero())
        .min()
}

/// Whether a merge queue row has its review in flight, and so is not the check's to ask about:
/// it waits in the queue for a reviewer, or its reviewer is running and has not been quiet past
/// [`REVIEWER_QUIET_CAP`]. Neither is the gatekeeper's to move.
pub fn queue_review_in_flight(row: &TodoItem, children: &ChildSessions) -> bool {
    if row.by != TodoBy::Queue {
        return false;
    }
    let mut reviewers = row.needs.iter().filter_map(|need| match need {
        TodoNeed::Child { id } => Some(id),
        _ => None,
    });
    match reviewers.next() {
        None => row.status == TodoStatus::Pending,
        Some(id) => children
            .child(id)
            .is_some_and(|child| child.quiet_for.unwrap_or(child.age) < REVIEWER_QUIET_CAP),
    }
}

/// How long a running reviewer may be quiet before its queue row is asked about - the same
/// thirty minutes a child gets to breathe ([`CHILD_ROOM_TO_BREATHE`]), measured from its last event
/// rather than its start: a review is long by nature, and only silence says it may be stuck.
pub const REVIEWER_QUIET_CAP: Duration = CHILD_ROOM_TO_BREATHE;

/// When a queue row quiet only because its reviewer is working becomes askable on its own  -
/// the clock half of [`queue_review_in_flight`], so a reviewer that wedges is asked about without
/// waiting for somebody to do something. `None` when no row is in that state.
pub fn when_a_queue_reviewer_goes_quiet(
    rows: &[TodoItem],
    children: &ChildSessions,
) -> Option<Duration> {
    rows.iter()
        .filter(|row| row.by == TodoBy::Queue)
        .flat_map(|row| row.needs.iter())
        .filter_map(|need| match need {
            TodoNeed::Child { id } => children.child(id).and_then(|child| {
                REVIEWER_QUIET_CAP
                    .checked_sub(child.quiet_for.unwrap_or(child.age))
                    .filter(|left| !left.is_zero())
            }),
            _ => None,
        })
        .min()
}

/// Whose row this is, in the words every sentence about a row uses - `yours`, `the
/// operator's`, the parent's own author string, or `the merge queue's`. One spelling for the
/// check's question and for a completion naming the rows that wait on it.
pub fn whose_row(by: &TodoBy) -> &str {
    match by {
        TodoBy::Operator => "the operator's",
        // The author string itself (`Parent <session id>`), verbatim: a child reading its own
        // board must be able to tell what it decided from what it was told, and by whom.
        TodoBy::Parent(author) => author.as_str(),
        // The queue is named as the queue, because that is what it is: not a session, not the
        // person, and not the model's own plan.
        TodoBy::Queue => "the merge queue's",
        TodoBy::Model => "yours",
        TodoBy::Peer(handle) => handle.as_str(),
    }
}

/// When a plan that is quiet only because a child is young becomes speakable: the shortest room
/// to breathe left among the children its rows wait on. This is the clock half of the silence -
/// without it a row would stay quiet until somebody happened to do something.
pub fn when_a_young_child_grows_up(
    rows: &[TodoItem],
    children: &ChildSessions,
) -> Option<Duration> {
    rows.iter()
        .flat_map(|row| row.needs.iter())
        .filter_map(|need| match need {
            TodoNeed::Child { id } => children.child(id).and_then(|child| {
                CHILD_ROOM_TO_BREATHE
                    .checked_sub(since_it_worked(child))
                    .filter(|left| !left.is_zero())
            }),
            _ => None,
        })
        .min()
}

/// A gap of time in words, rounded down to the coarsest unit that is not zero: the reader is
/// judging whether a child has been quiet too long, and a rounded-up minute would be the same
/// overstatement the sentence exists to avoid.
fn human_gap(gap: Duration) -> String {
    let secs = gap.as_secs();
    match secs {
        0 => "less than a second".to_string(),
        1 => "1 second".to_string(),
        2..=119 => format!("{secs} seconds"),
        120..=7199 => format!("{} minutes", secs / 60),
        _ => format!("{} hours", secs / 3600),
    }
}

/// Whether `row` is open and nothing it needs is unmet - the check's own reading of ready, for a
/// door that frees a row and must decide whether that is a turn.
pub fn is_ready(
    board: &[TodoItem],
    row: &TodoItem,
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> bool {
    matches!(row.status, TodoStatus::Pending | TodoStatus::InProgress)
        && unmet_needs(board, row, children, jobs).is_empty()
}

/// The plan a turn ended without finishing, as a message for the model, or `None` when there is
/// nothing to say. The trigger is pending work, so the list becomes a contract at the one moment
/// it can be honoured; an empty or fully completed list is silent.
pub fn unfinished_plan(
    rows: &[TodoItem],
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Option<String> {
    unfinished_plan_for(rows, board, None, children, jobs).map(|(text, _)| text)
}

/// The check's sentence and the row it named first, so the caller can remember the choice: the row
/// is named first again until it stops being askable, with the operator's ready rows ahead of it.
/// `rows` is the narrowed set, `board` the whole board.
pub fn unfinished_plan_for(
    rows: &[TodoItem],
    board: &[TodoItem],
    chosen: Option<&str>,
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Option<(String, String)> {
    unfinished_plan_naming(rows, board, chosen, children, jobs)
        .map(|(text, named)| (text, named.into_iter().next().unwrap_or_default()))
}

/// How many free rows one check names. Past it the rest are counted, so a wide plan stays a
/// check and not a listing of the board.
pub const FREE_HEADS_NAMED: usize = 8;

/// [`unfinished_plan_for`] with every free head it named, first the sticky one. Empty for the
/// nothing-can-start sentence, which names no row to do.
pub fn unfinished_plan_naming(
    rows: &[TodoItem],
    board: &[TodoItem],
    chosen: Option<&str>,
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Option<(String, Vec<String>)> {
    let PlanAsGraph { ready, blocked, .. } = as_a_graph(rows, board, children, jobs);
    let Some(next) = the_row_to_name(&ready, chosen) else {
        // A PARKED plan is said as itself, once, and never as a plan to unblock: every row left
        // waits on a person's answer, so "unblock one of these" names an act nobody here can do.
        if let Some(question) = parked_on_the_operator(board, children, jobs) {
            return Some((parked_said(&question), Vec::new()));
        }
        // The degenerate case, said out loud: an unfinished plan whose ready set is empty is a
        // plan to unblock, and silence would read as nothing to do. Except when everything left
        // waits on something that cannot be moved here - then nothing is the model's to move, and
        // the check either says nothing or re-asks the one wait that has no ending to report.
        if all_on_the_operator(&blocked, board, children, jobs) {
            let waiting = external_reasks_due(&blocked);
            let nowhere = dangling_reasks_due(&blocked);
            if waiting.is_empty() && nowhere.is_empty() {
                return None;
            }
            return Some((reask_said(&waiting, &nowhere), Vec::new()));
        }
        return (!blocked.is_empty()).then(|| (nothing_can_start(&blocked), Vec::new()));
    };
    // Every other ready row is a free head too: nothing on the board holds it, so it can run
    // beside the first. Ready order after the first, so the text moves only when the plan does.
    let others: Vec<&TodoItem> = ready
        .iter()
        .copied()
        .filter(|row| !std::ptr::eq(*row, next))
        .collect();
    // AND WHAT CANNOT START IS SAID, not merely skipped. A blocked row is invisible to the ask
    // - that is the whole point - so the model would otherwise learn nothing about the rows it
    // cannot be asked for, and a plan whose edges have gone stale would look like a shorter plan.
    let waiting = if blocked.is_empty() {
        String::new()
    } else {
        format!("\n{}", blocked_said(&blocked))
    };
    // The first check that names an operator's row after they add it says who put it there; a row
    // the model has already moved to in progress is one it knows about.
    let operator_added = next.by == TodoBy::Operator
        && next.status == TodoStatus::Pending
        && chosen != Some(next.content.as_str());
    if others.is_empty() {
        return Some((
            one_free_head(next, operator_added, board, children, jobs, &waiting),
            vec![next.content.clone()],
        ));
    }
    Some(several_free_heads(
        next,
        &others,
        operator_added,
        board,
        children,
        jobs,
        &waiting,
    ))
}

/// A row's bullet: its words, whose it is, and whether it is in progress. The head's card reads
/// the tail (`notice_card`), so the spelling is kept.
fn free_head_bullet(row: &TodoItem) -> String {
    // The state is said, not argued. *"marked in progress and still open"* and *"you were
    // asked about this one already"* invited a restatement in reply (113× *"still in progress"*
    // in one session), which is not a tool call and moves nothing.
    let who = whose_row(&row.by);
    match row.status {
        TodoStatus::InProgress => format!("  - {} — {who} (in progress)", row.content.trim()),
        _ => format!("  - {} — {who}", row.content.trim()),
    }
}

/// What may be done with a row, by its author: the model may mark its own row done and may not do
/// that to the operator's, and a parent's row no field of this tool disposes of.
fn free_head_advice(by: &TodoBy) -> &'static str {
    match by {
        TodoBy::Operator => {
            "The operator asked for it: do it, or mark it done with `todo_write`'s `operator` \
             field (quote it exactly)."
        }
        TodoBy::Parent(_) => {
            "Your parent asked for it: do it and say so in your reply; they retire the row."
        }
        TodoBy::Peer(_) => {
            "The agent driving this session asked for it: do it and say so in your reply; it \
             retires the row."
        }
        // The queue's rows are the one kind whose disposal is not a tool call: the verdict takes
        // the row off, so the advice names the two acts that are left.
        TodoBy::Queue => {
            "The merge queue's row; its reviewer has finished or gone quiet: read its reply, or \
             `task_message` it. The verdict takes the row off."
        }
        // The phrase below is matched by the head's notice fold, so it is kept whole.
        TodoBy::Model => {
            "Do it, or mark it done with `todo_write`'s `update` field (quote it exactly)."
        }
    }
}

/// The `wait_on` door for a row that may only be waiting, or empty. The model will not reach for
/// a door nobody named.
fn free_head_offer(
    row: &TodoItem,
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> String {
    match row.by {
        TodoBy::Model | TodoBy::Operator => the_wait_to_offer(
            row,
            &jobs.likeliest_wait(&row.content),
            board,
            children,
            jobs,
        ),
        _ => None,
    }
    .unwrap_or_default()
}

/// In progress with no wait at a turn's end is forgotten work: the line asks for the act, since a
/// question about its state only ever got the state restated.
const FORGOTTEN: &str = " It is in progress and waits on nothing: continue it now, or attach what \
                         it waits on with `todo_write`'s `wait_on`.";

/// The check when exactly one row can start: the shape the head's card and fold were written for.
fn one_free_head(
    next: &TodoItem,
    operator_added: bool,
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
    waiting: &str,
) -> String {
    let forgotten = if next.status == TodoStatus::InProgress {
        FORGOTTEN
    } else {
        ""
    };
    let head = if operator_added {
        "[todo check] The operator added this, and it is not done"
    } else {
        "[todo check] Not done"
    };
    format!(
        "{head}:\n{}\n{}{forgotten}{}{waiting}",
        free_head_bullet(next),
        free_head_advice(&next.by),
        free_head_offer(next, board, children, jobs),
    )
}

/// The recommendation for several free rows: they are independent in the DAG, so the check
/// recommends subagents for them.
const SUBAGENTS: &str = "These do not depend on each other: start each as a subagent with `task` \
                         (or a background job for a long command) and collect them.";

/// The check when several rows can start: every one is named, because none waits on another and
/// working them one at a time leaves the rest idle. The advice is said once per author.
fn several_free_heads(
    next: &TodoItem,
    others: &[&TodoItem],
    operator_added: bool,
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
    waiting: &str,
) -> (String, Vec<String>) {
    let all: Vec<&TodoItem> = std::iter::once(next)
        .chain(others.iter().copied())
        .collect();
    let named: Vec<&TodoItem> = all.iter().copied().take(FREE_HEADS_NAMED).collect();
    let bullets: Vec<String> = named.iter().map(|row| free_head_bullet(row)).collect();
    let more = match all.len() - named.len() {
        0 => String::new(),
        n => format!("\n  ({n} more can start, not listed)"),
    };
    let head = if operator_added {
        "[todo check] The operator added the first, and none of these is done"
    } else {
        "[todo check] Not done, and none of these waits on another"
    };
    let mut advice: Vec<&str> = Vec::new();
    for row in &named {
        let said = free_head_advice(&row.by);
        if !advice.contains(&said) {
            advice.push(said);
        }
    }
    let forgotten = if named.iter().any(|r| r.status == TodoStatus::InProgress) {
        " A row in progress here waits on nothing: continue it now, or attach what it waits on \
         with `todo_write`'s `wait_on`."
    } else {
        ""
    };
    // The door is offered for the first row only, by name: one `<the text above>` per check.
    let offer = free_head_offer(next, board, children, jobs);
    let offer = if offer.is_empty() {
        offer
    } else {
        format!(" About the first row:{offer}")
    };
    (
        format!(
            "{head}:\n{}{more}\n{SUBAGENTS} {}{forgotten}{offer}{waiting}",
            bullets.join("\n"),
            advice.join(" "),
        ),
        named.iter().map(|row| row.content.clone()).collect(),
    )
}

/// The `wait_on` the check offers a row that is only waiting, from what is running: the job or
/// subagent itself, and - for a job a PACKAGE runs - that package's turn, which is the only wait a
/// board like a seat's can make on it. `None` when there is nothing to offer.
fn the_wait_to_offer(
    row: &TodoItem,
    candidates: &[(&'static str, &str, &str, f64)],
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Option<String> {
    // A child's wait belongs to the row that NAMES it. A child another row already waits on is
    // not this row's to attach - that was a row steered at a stranger's turn, in a check that had
    // just said it waited on nothing - so it is dropped from the offer before the best one is picked.
    let mine = |id: &str| {
        row.needs
            .iter()
            .any(|n| matches!(n, TodoNeed::Child { id: named } if named == id))
    };
    let another_rows = |id: &str| {
        board.iter().any(|other| {
            other.content.trim() != row.content.trim()
                && other
                    .needs
                    .iter()
                    .any(|n| matches!(n, TodoNeed::Child { id: named } if named == id))
        })
    };
    let takeable: Vec<(&'static str, &str, &str, f64)> = candidates
        .iter()
        .copied()
        .filter(|(_, handle, _, _)| {
            let named = offered_as(jobs, handle);
            mine(named) || !another_rows(named)
        })
        .collect();
    let [(kind, handle, _, _), _rest @ ..] = takeable.as_slice() else {
        return None;
    };
    let (kind, handle) = (*kind, *handle);
    // Everything running, said the same way wherever it is named: a person cannot act on a wait
    // the offer never mentions, and a handle alone would read as one this board could make.
    let described: Vec<String> = takeable
        .iter()
        .take(3)
        .map(|(_, h, a, _)| said_running(h, a, jobs))
        .collect();
    let also = |from: usize| -> String {
        match described
            .get(from..)
            .map(|d| d.join(", "))
            .filter(|d| !d.is_empty())
        {
            Some(list) => format!(" Also running: {list}."),
            None => String::new(),
        }
    };
    // A package's job is the package's to wait on, and its TURN is what this board may attach - and
    // only while that turn is in flight, since a child that has ended is a wait already met.
    if let Some(package) = jobs.owner(handle) {
        if children.child(package).is_some() {
            return Some(format!(
                " If this row is only waiting on a package's turn — `{package}` is running \
                 `{handle}` — attach the wait instead of answering — `todo_write` {{\"wait_on\": \
                 [{{\"content\": \"<the text above>\", \"child\": \"{package}\"}}]}} — and this \
                 check stays quiet until that turn ends.{}",
                also(1)
            ));
        }
        // A package that is not turning has nothing this board could wait on, and its job is still
        // the package's: named as such, with no door - a wait on it would never end here.
        return Some(also(0));
    }
    Some(format!(
        " If this row is only waiting on a running job or subagent, attach the wait instead of \
         answering — `todo_write` {{\"wait_on\": [{{\"content\": \"<the text above>\", \"{kind}\": \
         \"{handle}\"}}]}} — and this check stays quiet until it ends.{}",
        also(1)
    ))
}

/// What an offer would NAME for `handle`: a package's job is offered as that package's turn,
/// anything else as its own handle.
fn offered_as<'a>(jobs: &'a RunningJobs, handle: &'a str) -> &'a str {
    jobs.owner(handle).unwrap_or(handle)
}

/// One running job or child as the offer names it: `` `j12` (cargo bench) ``, or - for a job a
/// package runs - `` `K1` is running `j83509` ``, because the board it is said to is not the one
/// running it and a bare handle would read as a wait that board could make.
fn said_running(handle: &str, about: &str, jobs: &RunningJobs) -> String {
    let short = said_short(about);
    let said = if short == "no description" {
        String::new()
    } else {
        format!(" ({short})")
    };
    match jobs.owner(handle) {
        Some(package) => format!("`{package}` is running `{handle}`{said}"),
        None => format!("`{handle}`{said}"),
    }
}

/// The question a plan is PARKED on: every open row waits on the operator - directly, or through
/// a row that waits on a row that does - so there is nothing to start and nothing to unblock.
/// `None` unless that is the whole story: a row that can start, or a chain ending at a job, a
/// child, a peer or another board, is the plan's own and keeps today's check. Read over the BOARD
/// and not the narrowed set, because a row the check is silent about is still one of the plan's.
pub fn parked_on_the_operator(
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Option<String> {
    let open: Vec<&TodoItem> = board
        .iter()
        .filter(|row| matches!(row.status, TodoStatus::Pending | TodoStatus::InProgress))
        .collect();
    if open.is_empty() {
        return None;
    }
    // A fixed point over the open rows, each mapped to the question its chain ends on. The
    // operator is the ONLY root here: a chain that bottoms out anywhere else leaves the row
    // unrooted, the whole plan is not parked, and it answers `None` below.
    let mut parked: BTreeMap<&str, String> = BTreeMap::new();
    loop {
        let before = parked.len();
        for row in &open {
            let key = row.content.trim();
            if parked.contains_key(key) {
                continue;
            }
            let unmet = unmet_needs(board, row, children, jobs);
            // Every need must be the person's, or a row already rooted in them, and the question
            // is the first one the chain passes through.
            let mut question: Option<String> = None;
            let mut rooted = !unmet.is_empty();
            for (name, fate) in &unmet {
                match fate {
                    NeedFate::OperatorAsked => question = question.or_else(|| Some(name.clone())),
                    NeedFate::NotDone => match parked.get(name.trim()) {
                        Some(q) => question = question.or_else(|| Some(q.clone())),
                        None => rooted = false,
                    },
                    _ => rooted = false,
                }
            }
            if let (true, Some(question)) = (rooted, question) {
                parked.insert(key, question);
            }
        }
        if parked.len() == before {
            break;
        }
    }
    if open
        .iter()
        .any(|row| !parked.contains_key(row.content.trim()))
    {
        return None;
    }
    open.iter()
        .find_map(|row| parked.get(row.content.trim()).cloned())
}

/// The check's one line for a parked plan: what is waited on, and that nothing here is the model's
/// to move. It names no act, because the answer is the person's and it wakes the session itself.
fn parked_said(question: &str) -> String {
    format!(
        "{PARKED_SAID} waiting on the operator's answer to \"{}\" — every row left waits on \
         it, so there is nothing to start and nothing here to unblock.",
        question.trim()
    )
}

/// The prefix of the check's line for a plan PARKED on a person's answer, and of the one for an
/// all-waiting plan being RE-asked. The prefix is the sentence's identity: a door that would wake
/// the model reads it and needs no flag carried beside the text.
pub const PARKED_SAID: &str = "[todo check] parked:";
pub const WAITING_SAID: &str = "[todo check] waiting:";

/// Whether this check says something but names NO act the model can take: the PARKED line and the
/// WAITING re-ask. Both are said for the record and open no turn - a session woken to read either
/// one spends its whole prompt on a sentence that tells it to wait, and the answer or the ending
/// that wakes it arrives on its own. [`nothing_can_start`] is NOT one of them: it names an act on
/// the board. Nor is a check that names a row.
pub fn check_names_no_act(text: &str) -> bool {
    let body = text.trim_start();
    body.starts_with(PARKED_SAID) || body.starts_with(WAITING_SAID)
}

/// Is everything that is blocked waiting, in the end, on something no pass of this check can move?
/// A row is, when every unmet need is an unanswered question, a running job, child or process, or
/// a row that is itself rooted. Empty is `false`: there is nothing to be silent about.
fn all_on_the_operator(
    blocked: &[(&TodoItem, Vec<(String, NeedFate)>)],
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> bool {
    if blocked.is_empty() {
        return false;
    }
    // A fixed point over the BOARD, not over the blocked set: a row the check is silent about
    // because its child is working is not in `blocked`, and a row that waits on it bottoms out in
    // that child - which is how a chain of rows read as a plan to fix while a package was working.
    let mut on: BTreeSet<&str> = BTreeSet::new();
    loop {
        let before = on.len();
        for row in board {
            let key = row.content.trim();
            if on.contains(key) {
                continue;
            }
            let unmet = match blocked.iter().find(|(b, _)| b.content.trim() == key) {
                Some((_, unmet)) => unmet.clone(),
                None => unmet_needs(board, row, children, jobs),
            };
            // A running job and a child still young are roots
            // the check is silent about everywhere else (`todo_write` promises it), so a plan
            // blocked only on them is not a plan to fix either.
            let rooted = unmet.iter().all(|(name, fate)| match fate {
                NeedFate::OperatorAsked
                | NeedFate::JobRunning
                | NeedFate::JobUnseen
                | NeedFate::MonitorWatching => true,
                // And a live process: it ends on its own, so nothing here can move it.
                NeedFate::PidRunning => true,
                // And a peer that was asked: the answer comes through the room's pass, so the rest
                // of the plan keeps going and this row is nobody's to unblock.
                NeedFate::PeerAsked => true,
                // A room item the room is working on is a root too: not the plan's to move, and a
                // plan blocked only on it is not a plan to fix.
                NeedFate::RoomWorking => true,
                // And something outside the machine, inside its quiet window or past it: a wait
                // nobody here can see end is a wait all the same, so a board that waits on nothing
                // else is not a plan to fix. Past the window it is re-asked, once per doubling
                // window, by [`external_reasks_due`] - not by the "plan to fix" sentence.
                NeedFate::External | NeedFate::ExternalLapsed(_) => true,
                // And the operator's verdict on a page: theirs to write, the sweep's to read, so a
                // plan whose rows wait on nothing else is not a plan to fix.
                NeedFate::OperatorDeciding => true,
                // A wait that NAMES NOTHING on the board - a job handle or an outside process
                // written as a prose `needs` entry. The check can neither see it end nor resolve
                // it, so it is a wait, re-asked at most once a window by [`dangling_reasks_due`].
                NeedFate::NoSuchRow => true,
                NeedFate::ChildRunning(child) => has_room_to_breathe(child),
                NeedFate::NotDone => on.contains(name.trim()),
                _ => false,
            });
            if rooted {
                on.insert(key);
            }
        }
        if on.len() == before {
            break;
        }
    }
    blocked
        .iter()
        .all(|(row, _)| on.contains(row.content.trim()))
}

/// The rows of an all-waiting plan whose `external` wait has crossed a re-ask window: each with the
/// wait's own words and the threshold it crossed. This is the whole reason such a board is spoken
/// about at all - every other root of [`all_on_the_operator`] ends by itself and reports itself, and
/// an `external` wait is the one thing that cannot, so it is asked about once per window and then
/// left for twice as long again.
fn external_reasks_due<'a>(
    blocked: &[(&'a TodoItem, Vec<(String, NeedFate)>)],
) -> Vec<(&'a TodoItem, String, Duration)> {
    blocked
        .iter()
        .filter_map(|(row, unmet)| {
            // The widest crossing on the row, with the words that name it: a row waiting on two
            // outside things is asked about the one that has stood longest.
            let hit = unmet
                .iter()
                .filter_map(|(name, fate)| match fate {
                    NeedFate::ExternalLapsed(crossed) => Some((name, *crossed)),
                    _ => None,
                })
                .max_by(|(_, a), (_, b)| a.cmp(b));
            hit.map(|(name, crossed)| (*row, name.clone(), crossed))
        })
        .collect()
}

/// The rows of an all-waiting plan whose wait names NOTHING on the board -
/// [`NeedFate::NoSuchRow`], e.g. `waits on "job j11962"`. The check cannot see it end, so the act
/// that ends it is the model's, said once a window rather than once a pass.
fn dangling_reasks_due<'a>(
    blocked: &[(&'a TodoItem, Vec<(String, NeedFate)>)],
) -> Vec<(&'a TodoItem, String)> {
    blocked
        .iter()
        .filter_map(|(row, unmet)| {
            unmet.iter().find_map(|(name, fate)| {
                matches!(fate, NeedFate::NoSuchRow).then(|| (*row, name.clone()))
            })
        })
        .collect()
}

/// The check's line for an all-waiting plan with something to re-ask: what is waited on, how long it
/// has stood, and the acts that end the question. It says no "plan to fix" and names no row to do,
/// because there is none. Its lines are NOT `  - ` bullets on purpose: the head's plan card reads a
/// bullet as a row to act on, and this notice is one line of prose exactly like [`parked_said`], which
/// is drawn whole. Its words carry the crossed threshold and nothing that grows, so the clock
/// paces it by what it already said instead of reading it as news every pass.
fn reask_said(
    waiting: &[(&TodoItem, String, Duration)],
    nowhere: &[(&TodoItem, String)],
) -> String {
    let mut lines: Vec<String> = waiting
        .iter()
        .map(|(row, name, crossed)| {
            format!(
                "  `{}` waits on `{name}`, outside letibot and over {}. If it has ended, act on the row \
                 and complete it; if it has not, attach the wait again with `todo_write`'s `wait_on` \
                 for another {}; if nothing outside is in the way after all, take it off with \
                 `\"detach\": true`.",
                row.content.trim(),
                human_gap(*crossed),
                human_gap(*crossed * 2),
            )
        })
        .collect();
    lines.extend(nowhere.iter().map(|(row, name)| {
        format!(
            "  `{}` waits on `{name}` (no such row on this board), so nothing here can see it end. Add \
             the row it names, or attach the wait that fits it (`wait_on` with the job handle, or \
             `external` with what it is); if it names nothing at all, take it off with \
             `\"detach\": true`.",
            row.content.trim(),
        )
    }));
    format!(
        "{WAITING_SAID} every row left waits on something that cannot be moved from here, so \
         there is nothing to start and nothing is wrong with the plan. Asked once per window, never \
         once per pass:\n{}",
        lines.join("\n")
    )
}

/// Whether every open row of this plan waits on something no pass of the check can move: the clock's
/// own copy of the reason [`unfinished_plan_naming`] comes up with nothing to say. The clock asks
/// this so it can pace the plan by its re-ask schedule rather than by its ladder.
pub fn plan_is_all_waits(rows: &[TodoItem], children: &ChildSessions, jobs: &RunningJobs) -> bool {
    let PlanAsGraph { ready, blocked, .. } = as_a_graph(rows, rows, children, jobs);
    ready.is_empty() && all_on_the_operator(&blocked, rows, children, jobs)
}

/// Which ready row the check names: the operator's open, ready rows first, then the row already
/// asked about while it is still ready, then the head of the ready set. One function, so the
/// clock, the text and a child's own board cannot rank differently.
fn the_row_to_name<'a>(ready: &[&'a TodoItem], chosen: Option<&str>) -> Option<&'a TodoItem> {
    let theirs = |row: &&TodoItem| row.by == TodoBy::Operator;
    let named = |row: &&TodoItem| chosen == Some(row.content.as_str());
    let ready = || ready.iter().copied();
    ready()
        .find(|row| theirs(row) && named(row))
        .or_else(|| ready().find(theirs))
        .or_else(|| ready().find(named))
        .or_else(|| ready().next())
}

/// Why a row cannot start: one need the board does not meet, and the reason. Everything that is
/// not a done row is unmet - a condition nobody can evaluate must never read as met.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeedFate {
    /// The row it names is on the board and is not `Completed`.
    NotDone,
    /// The row it names is one the operator struck off. Not `NotDone`: telling the reader to go and
    /// finish work nobody owes is the nag this check exists not to produce.
    StruckOff,
    /// The name matches no row on the board - a re-worded row, a deleted one, or a name that was
    /// never right. The common case, and the one the message has to make repairable.
    NoSuchRow,
    /// The name matches more than one row, so which one is meant is not knowable - the house rule
    /// [`TodoBoard::set_operator_states`] already keeps for an ambiguous name.
    Ambiguous,
    /// A [`TodoNeed`] kind this build cannot evaluate - see that enum's `Unknown` variant.
    UnknownKind,
    /// A child this daemon is running: the row cannot start until it finishes. It carries the
    /// child's facts and not a verdict - [`child_said`] makes the verdict - so a young child can
    /// carry this fate and never be spoken about.
    ChildRunning(RunningChild),
    /// A background job this session is running: the row cannot start until it ends, any ending.
    /// It carries no payload because a job needs no steering - the daemon delivers its settlement
    /// as a turn of its own.
    JobRunning,
    /// A job the reading could not see at all: its board's snapshot does not list it and cannot
    /// vouch for the list's completeness. Not met, and not an ending either.
    JobUnseen,
    /// A process this host still has, by pid: [`NeedFate::JobRunning`]'s sibling one door over.
    PidRunning,
    /// A monitor still watching - [`NeedFate::JobRunning`]'s sibling: the row cannot start
    /// until it ends, and the check is silent about the row while it watches.
    MonitorWatching,
    /// A job or child that has ended and whose completion the model has not digested yet. Not met:
    /// the row's answer is in a completion the model has not acted on.
    EndedUnread,
    /// The room is working on the item this row holds, so the row is silent about it: the holder
    /// said what it waits for and the room is carrying it, so there is nothing the plan could do.
    RoomWorking,
    /// The operator was asked a question and has not answered it; the name beside it is the
    /// question. Blocked, and the rest of the plan keeps going.
    OperatorAsked,
    /// Another session was asked a question and has not answered; the name is that session and
    /// the question. Like [`NeedFate::OperatorAsked`], the row is a root of the check's silence and
    /// the settlement is the room's to deliver.
    PeerAsked,
    /// A row of ANOTHER board - a seat's, another session's - has not been finished there yet. The
    /// name is that board and the row, and the wait sweep is what frees the edge.
    BoardWaiting,
    /// The operator has a verdict to write on a PAGE - a vetting document, not a card. The name is
    /// the page and its key with how far the vetting has got. Not the plan's to move: the sweep
    /// re-reads the document and frees the edge when every key the wait wants holds a verdict.
    OperatorDeciding,
    /// Something outside this machine's bookkeeping, in the row's own words, inside its quiet
    /// window. Not met, and not this plan's to move: nothing here can tell when it ended.
    External,
    /// Outside letibot and past its first quiet window: the wait is still a wait, and what crossed
    /// is the silence about it. Carries the threshold its line says.
    ExternalLapsed(Duration),
}

/// The rows the check may speak about, read as a graph - split by whether they can start.
struct PlanAsGraph<'a> {
    /// The READY rows, in [`open_priority`]'s order.
    ready: Vec<&'a TodoItem>,
    /// The rest, each with what it waits for that the board does not give it.
    blocked: Vec<(&'a TodoItem, Vec<(String, NeedFate)>)>,
}

/// The plan as a graph: which of the check's rows can start, and what the rest wait on. `rows`
/// is the narrowed set and `board` the whole board, because an edge is met by a row that is done
/// and the narrowing removes done rows.
fn as_a_graph<'a>(
    rows: &'a [TodoItem],
    board: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> PlanAsGraph<'a> {
    let queue = open_priority(rows);
    let mut ready = Vec::new();
    let mut blocked = Vec::new();
    for row in queue.iter().copied() {
        let unmet = unmet_needs(board, row, children, jobs);
        if unmet.is_empty() {
            ready.push(row);
        } else {
            blocked.push((row, unmet));
        }
    }
    PlanAsGraph { ready, blocked }
}

/// What this row waits for that the board does not give it - empty when the row is ready. Names
/// are matched against trimmed content, the same key every other door uses. A child is answered
/// by `children` and a job by `jobs`, and a handle neither holds is an ending: met.
fn unmet_needs(
    board: &[TodoItem],
    row: &TodoItem,
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Vec<(String, NeedFate)> {
    let mut out = Vec::new();
    for need in &row.needs {
        match need {
            TodoNeed::Row { content } => {
                let want = content.trim();
                let hits: Vec<&TodoItem> =
                    board.iter().filter(|t| t.content.trim() == want).collect();
                match hits.as_slice() {
                    // The one answer that is MET. A single row, and it is done.
                    [one] if one.status == TodoStatus::Completed => {}
                    // A row the operator struck off is not work that is coming, and it is not still
                    // open either: its own fate, whose sentence says to re-word the edge.
                    [one] if one.status == TodoStatus::Cancelled => {
                        out.push((content.clone(), NeedFate::StruckOff))
                    }
                    [_] => out.push((content.clone(), NeedFate::NotDone)),
                    [] => out.push((content.clone(), NeedFate::NoSuchRow)),
                    _ => out.push((content.clone(), NeedFate::Ambiguous)),
                }
            }
            // A child the daemon is running is not met - it has not finished - and what is pushed
            // is the daemon's reading, not a verdict. The id is the name the message prints, and
            // what `task_result` collects by.
            TodoNeed::Child { id } => {
                if let Some(child) = children.child(id) {
                    out.push((id.clone(), NeedFate::ChildRunning(*child)));
                } else if jobs.is_digesting(id) {
                    // Finished, and its completion not digested yet - see
                    // [`waits_on_an_undigested_ending`].
                    out.push((id.clone(), NeedFate::EndedUnread));
                }
            }
            // A job the session is running is not met, and its handle is the name the message
            // prints because that is what `job_output` is given; a handle the snapshot does not
            // hold is a job that ended. A monitor still watching is the same, one name over.
            TodoNeed::Monitor { name } => {
                if jobs.is_watching(name) {
                    out.push((name.clone(), NeedFate::MonitorWatching));
                }
            }
            TodoNeed::Job { handle } => {
                if jobs.is_running(handle) {
                    out.push((handle.clone(), NeedFate::JobRunning));
                } else if jobs.is_uncertain() {
                    // The reader could not see the job list: an absence is not an ending, and the
                    // row must not read as work that can start.
                    out.push((handle.clone(), NeedFate::JobUnseen));
                } else if jobs.is_digesting(handle) {
                    // Ended, and its completion not digested yet - not met until the model has
                    // had a turn with it: see [`waits_on_an_undigested_ending`].
                    out.push((handle.clone(), NeedFate::EndedUnread));
                }
            }
            // A process somebody else started: alive is not met, and gone is the ending - which is
            // why the edge carries the start time it was waited on.
            TodoNeed::Pid { pid, start } => {
                if jobs.is_running_pid(*pid, *start) {
                    out.push((format!("pid {pid}"), NeedFate::PidRunning));
                }
            }
            // The room is working on it, so the edge is not met; the name printed is the room's own
            // `#3`, which is what its verbs take. A quiet room edge is met: nothing outside will
            // move the item, so it is the holder's own work.
            TodoNeed::Room {
                item,
                working: true,
            } => out.push((format!("#{item}"), NeedFate::RoomWorking)),
            TodoNeed::Room { working: false, .. } => {}
            // The operator has not answered, so the edge is not met, and the name printed is the
            // question - what the model has to work out while it waits. An answered edge is met.
            TodoNeed::Operator { question, .. } => {
                out.push((question.clone(), NeedFate::OperatorAsked))
            }
            // An ask is the peer's answer and nothing here can move it, so the row is blocked and
            // the fate is quiet: the settlement arrives through A's room pass, and the sentence
            // names the door that takes the wait off.
            TodoNeed::Ask {
                of, question, ask, ..
            } => out.push((
                format!("`{of}` — \"{}\" (ask #{ask})", question.trim()),
                NeedFate::PeerAsked,
            )),
            // The other side of an ask is MET: the asker's row waits for this board, not the
            // other way round, so the row that carries it is the model's own work now.
            TodoNeed::Owed { .. } => {}
            TodoNeed::Answered { .. } => {}
            // Another board's row is not this board's to finish, so the edge holds - and the sweep
            // takes it off the moment that board's row is done, which is what frees this row.
            TodoNeed::Todo { seat, content } => out.push((
                format!("{}'s \"{}\"", seat.trim(), content.trim()),
                NeedFate::BoardWaiting,
            )),
            // A merge-queue row is the same shape one queue over: this board cannot land it, and the
            // sweep frees the edge - and closes the row - when the branch lands.
            TodoNeed::Queue { id } => out.push((format!("queue `{id}`"), NeedFate::BoardWaiting)),
            // A queued start: the placement service frees the edge when it places or ends the hold.
            TodoNeed::Placement { id, position, .. } => out.push((
                format!("placement hold `{id}` (#{position} in line)"),
                NeedFate::BoardWaiting,
            )),
            // Nothing here can watch it, so it is not met - and the words are the name, because they
            // are all the edge has.
            TodoNeed::External { what, since_ms: _ } => {
                let fate = match external_quiet_left(need, jobs.now_ms()) {
                    Some(_) => NeedFate::External,
                    // Past the first window: the threshold it has crossed travels with the fate, so
                    // the words say 6 h at 7 h and do not change again until the next window.
                    None => NeedFate::ExternalLapsed(external_window_crossed(need, jobs.now_ms())),
                };
                out.push((what.clone(), fate));
            }
            // The operator's verdict on a page. The sweep reads the document and writes how much of
            // it is decided into the edge, so the row carries where the vetting stands. Not met is
            // never a verdict: a server that cannot be reached, a document that is not there and a
            // key nobody has decided all leave the row waiting.
            TodoNeed::Decision {
                artifact, progress, ..
            } => {
                let label = decisions::Want::from_need(need)
                    .map(|(a, d, w)| w.label(&a, &d))
                    .unwrap_or_else(|| format!("{artifact}, which key is not said"));
                let name = match progress.as_deref() {
                    Some(line) if !line.is_empty() => format!("{label} — {line}"),
                    _ => label,
                };
                out.push((name, NeedFate::OperatorDeciding));
            }
            TodoNeed::Unknown => out.push((String::new(), NeedFate::UnknownKind)),
        }
    }
    out
}

/// One blocked row, as the message says it - `` `deploy` waits on `run the tests` (still open) ``.
fn blocked_line(row: &TodoItem, unmet: &[(String, NeedFate)]) -> String {
    let waits: Vec<String> = unmet
        .iter()
        .map(|(name, fate)| match fate {
            NeedFate::NotDone => format!("`{name}` (still open)"),
            // Said as the OPERATOR's act and not as a plan state, because that is what the
            // reader has to act on: nobody is going to finish this row, and the fix is the model's
            // own - drop the need, or point it at work that can happen.
            NeedFate::StruckOff => format!(
                "`{name}` (struck off by the operator — this edge can never be met; re-send this \
                 row in `todos` with that need removed)"
            ),
            NeedFate::NoSuchRow => format!("`{name}` (no such row on this board)"),
            NeedFate::Ambiguous => format!("`{name}` (two rows on this board say that)"),
            NeedFate::UnknownKind => {
                "a dependency of a kind this build cannot evaluate".to_string()
            }
            // A child is not named the way a row is: its id is handed to `task_result`, so the
            // sentence says which child and how long it has run before anything else.
            NeedFate::ChildRunning(child) => format!(
                "the child `{name}`, running {} — {}",
                human_gap(child.age),
                child_said(child)
            ),
            // A job is named by its handle, the one `job_list` and `job_output` are given, and
            // the sentence says the two things the reader needs and nothing else: the blocker is
            // still there, and it is not theirs to move - the settlement is already on its way.
            NeedFate::JobRunning => format!(
                "the job `{name}`, still running — its completion reaches you as soon as it ends"
            ),
            // The one sentence that says what the reader does NOT know: a missing handle on a
            // snapshot that skipped frames is not an ended job, and a row read as ready here
            // would be a row asked to start on a lie. A newer daemon's skipped frames or this
            // build's own - never an older daemon's, whose list is a list.
            NeedFate::JobUnseen => format!(
                "the job `{name}`, which this board cannot see — the head it reads skipped frames \
                 it could not read, so an absence is not an ending: the wait stands until it can be \
                 read"
            ),
            NeedFate::PidRunning => format!(
                "the process `{name}`, still running — nothing here reports its exit, so this row \
                 is asked about once it is gone"
            ),
            NeedFate::MonitorWatching => format!(
                "the monitor `{name}`, still watching — its firing reaches you as soon as it fires"
            ),
            // A room item is named by the number the room's own verbs take, and the sentence
            // says the one thing that ends the silence: the wait, which the holder clears itself.
            NeedFate::RoomWorking => format!(
                "the room item `{name}`, which you hold and told the room you are waiting on — the \
                 check stays quiet until that wait ends"
            ),
            NeedFate::EndedUnread => format!(
                "`{name}`, which has ended — its completion is reaching you; read it before \
                 this row is asked about"
            ),
            // Said as the reader's own fact: nothing outside is going to report its ending here, so
            // the one act that ends the silence is moving the row.
            NeedFate::External => format!(
                "{name} (outside letibot — nothing here can tell when it ends, so the check stays \
                 quiet on this row for {} from when the wait was attached)",
                human_gap(EXTERNAL_QUIET)
            ),
            // Past the window the sentence names the three acts that end the question.
            NeedFate::ExternalLapsed(crossed) => format!(
                "{name} (outside letibot, waited on for over {}). If it has ended, act on the row \
                 and complete it; if it has not, attach the wait again — `todo_write` \
                 {{\"wait_on\": [{{\"content\": \"{}\", \"external\": \"<what it waits on>\"}}]}} \
                 — for another {}; if nothing outside is in the way after all, take it off with \
                 `\"detach\": true`",
                human_gap(*crossed),
                row.content.trim(),
                // The next window is twice this one: the sentence says the backoff it is offering.
                human_gap(*crossed * 2),
            ),
            // The operator's sentence names no act, because none is the model's: a person
            // answers this one, and a model must not decide for somebody still thinking.
            NeedFate::OperatorAsked => format!(
                "the OPERATOR — they were asked \"{name}\" and have not answered yet. The answer \
                 is theirs to give: it reaches you by itself, and this row starts then. Keep going \
                 with any other row that can start meanwhile"
            ),
            // A peer is a person's sibling one door over: the answer arrives by itself, the row is
            // not the model's to unblock, and the detach door is named for a wait it gives up on.
            NeedFate::PeerAsked => format!(
                "the SESSION {name}, which has not answered yet. Keep going with the rest of the \
                 plan meanwhile — the answer reaches you by itself and this row is released when it \
                 does. If the wait is pointless, take it off — `todo_write` {{\"wait_on\": \
                 [{{\"content\": \"{}\", \"detach\": true}}]}} — which also withdraws the question \
                 from the room.",
                row.content.trim()
            ),
            // Another seat's row: the model reads whose work it is and that nothing here has to be
            // done about it - the note arrives when that board finishes it.
            NeedFate::BoardWaiting => format!(
                "{name}, another board's row. Keep going with the rest of the plan — you are told \
                 the moment it is finished there, and this row is released then. If the wait is \
                 pointless, take it off — `todo_write` {{\"wait_on\": [{{\"content\": \"{}\", \
                 \"detach\": true}}]}}",
                row.content.trim()
            ),
            // The operator's verdict on a page: the decision is theirs and the read is the daemon's.
            // No act here moves it - a model must not decide for a person still reading - so the
            // sentence says whose it is and that the verdict itself releases the row.
            NeedFate::OperatorDeciding => format!(
                "{name} — the OPERATOR's decision, on the page. The verdict is theirs to write: \
                 the page is re-read on its own and this row starts when it is decided. Keep going \
                 with any other row that can start meanwhile"
            ),
        })
        .collect();
    format!("`{}` waits on {}", row.content.trim(), waits.join(", "))
}

/// What a live child is doing, as the daemon can see it: working, between turns, quiet, or
/// showing nothing yet. One judgement, so the idle check's sentence and `task_result` cannot
/// disagree about one child - between turns is a word away, quiet is a look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildDoing {
    /// A turn is in flight and the child's own log moved inside the window.
    Working,
    /// No turn is in flight and the child is still here - parked, and reachable by a message.
    BetweenTurns,
    /// A turn is in flight and nothing has been published for longer than the window.
    Quiet,
    /// Nothing has been published in it at all, so the daemon has no evidence either way.
    NoEvidence,
    /// The reader could not read the child's state at all - a daemon from a newer build, or frames
    /// this build skipped. Not an absence of work: an absence of evidence. A daemon from an older
    /// build is read like this one ([`RunningChild::older_daemon`] is the note that carries it).
    Unknown,
}

impl ChildDoing {
    /// The state in the words both doors use - one spelling, so a reader who has read the
    /// notice and then called `task_result` reads the same state and not two paraphrases of it.
    pub fn said(self) -> &'static str {
        match self {
            ChildDoing::Working => "working",
            ChildDoing::BetweenTurns => "between turns",
            ChildDoing::Quiet => "quiet",
            ChildDoing::NoEvidence => "showing nothing yet",
            ChildDoing::Unknown => "cannot say",
        }
    }
}

/// Which of those states this reading is: the two axes are whether anything is running and
/// whether anything has moved. A reader that wants the evidence rather than the name takes
/// [`child_evidence`].
pub fn child_doing(child: &RunningChild) -> ChildDoing {
    // Said before the two axes: they are a verdict on evidence this reader does not have, and a
    // child whose state could not be read must never be drawn as one that ended or went quiet.
    if child.unknown.is_some() {
        return ChildDoing::Unknown;
    }
    match (child.working, child.quiet_for) {
        // Moving: this is the state the check must NOT speak about.
        (true, Some(gap)) if gap < CHILD_QUIET_ENOUGH_TO_LOOK => ChildDoing::Working,
        // A turn is in flight and nothing has come out of it for longer than the window.
        (true, _) => ChildDoing::Quiet,
        // No turn in flight and something has been published: the turn ended and the child is
        // parked. A child still opening reads the same way; what this can say is that nothing is
        // running in it.
        (false, Some(_)) => ChildDoing::BetweenTurns,
        (false, None) => ChildDoing::NoEvidence,
    }
}

/// The evidence under the name, in the one clause both doors print - a second rendering would be
/// a second answer about one child.
pub fn child_evidence(child: &RunningChild) -> String {
    if let Some(why) = child.unknown {
        return why.to_string();
    }
    let turn = if child.working {
        "a turn is in flight"
    } else {
        "no turn is in flight"
    };
    let moved = match child.quiet_for {
        Some(gap) => format!("its last event was {} ago", human_gap(gap)),
        None => "nothing has been published in it".to_string(),
    };
    // The working arm reads as one parenthetical (`a turn is in flight, its last event …`), the
    // others as two clauses joined by `and`. Same facts, and the sentence keeps its shape.
    if child.working {
        format!("{turn}, {moved}")
    } else {
        format!("{turn} and {moved}")
    }
}

/// What the check says about a child it is waiting on: the evidence and the steering, in one
/// clause. Liveness alone says the child has not died and nothing about whether it is stuck, so
/// the steering follows [`ChildDoing`]. A child on an older daemon gets [`older_daemon_said`]
/// beside whichever it is: the skew is a fact about the install and never the verdict.
fn child_said(child: &RunningChild) -> String {
    let said = match child_doing(child) {
        ChildDoing::Working => format!("it is working ({})", child_evidence(child)),
        // The state that had no sentence: a child whose turn has ended is parked, not stuck, and
        // the one door that reaches a parked child is its parent's message.
        ChildDoing::BetweenTurns => format!(
            "{} — nothing is running in it, so it is between turns, and a word from you is what \
             starts one: `task_message` reaches a parked child, and `task_result` reads what it \
             answered last",
            child_evidence(child)
        ),
        ChildDoing::Quiet | ChildDoing::NoEvidence => format!(
            "{} — check whether it is stuck: `task_result` with its id says where it got to, and \
             `job_kill` stops a child that is wedged",
            child_evidence(child)
        ),
        // Nothing here can look at it, and a guess is worse than the truth: the row waits. Kept for
        // a reading with a hole in it - skipped frames, a newer daemon - and never for an older
        // one, whose every frame is read.
        ChildDoing::Unknown => format!(
            "this board cannot say whether it is stuck: {} — unknown is not ended, so the row \
             waits until it can be read",
            child_evidence(child)
        ),
    };
    match child.older_daemon {
        Some((daemon, here)) => format!("{said} — {}", older_daemon_said(daemon, here)),
        None => said,
    }
}

/// The note on a child whose daemon is from an older build - the skew a deploy leaves behind until
/// the session restarts - in the words both doors say it: the board's row, and `leticode_status`'s
/// `protocol_skew`. Everything an older daemon sends this build reads, so the note names both
/// builds and the act that ends the skew, and is said BESIDE what the child is doing, never instead
/// of it: a child that is really quiet is worth a look on any build.
pub fn older_daemon_said(daemon: u32, here: u32) -> String {
    format!(
        "the daemon is on protocol {daemon} and this bridge on {here}: an older build, expected \
         after a deploy until the session restarts — restarting the session picks up the new build"
    )
}

/// What the check says about the rows it cannot ask for, in one line, so the model learns the
/// plan is not empty but stuck. Three leads, because a row, a child and a job ask different things
/// of the reader; a row with more than one kind of need goes with the furthest one.
fn blocked_said(blocked: &[(&TodoItem, Vec<(String, NeedFate)>)]) -> String {
    let mut said: Vec<String> = Vec::new();
    for lead in [
        "cannot start yet",
        "waiting on a child that is still running",
        "waiting on a job that is still running",
        "waiting on the operator",
        "waiting on the operator's decision on a page",
        "waiting on another session",
    ] {
        let lines: Vec<String> = blocked
            .iter()
            .filter(|(_, unmet)| lead_of(unmet) == lead)
            .map(|(row, unmet)| blocked_line(row, unmet))
            .collect();
        if !lines.is_empty() {
            said.push(format!(
                "{} {lead}: {}.",
                rows_count(lines.len()),
                lines.join("; ")
            ));
        }
    }
    said.join(" ")
}

/// [`blocked_said`]'s classification, split out because a closure cannot be called by name in the
/// filter there. A row goes with the operator, then a peer, then the child, then the job, then plain
/// rows: the lead names the thing the plan is least able to answer.
fn lead_of(unmet: &[(String, NeedFate)]) -> &'static str {
    // The operator first: a person is the blocker the plan can least move, and the lead that
    // carries the instruction to keep going and try the question meanwhile.
    if unmet
        .iter()
        .any(|(_, fate)| matches!(fate, NeedFate::OperatorAsked))
    {
        "waiting on the operator"
    } else if unmet
        .iter()
        .any(|(_, fate)| matches!(fate, NeedFate::PeerAsked))
    {
        "waiting on another session"
    } else if unmet
        .iter()
        .any(|(_, fate)| matches!(fate, NeedFate::OperatorDeciding))
    {
        "waiting on the operator's decision on a page"
    } else if unmet
        .iter()
        .any(|(_, fate)| matches!(fate, NeedFate::BoardWaiting))
    {
        "waiting on another board's row"
    } else if unmet
        .iter()
        .any(|(_, fate)| matches!(fate, NeedFate::ChildRunning(_)))
    {
        "waiting on a child that is still running"
    } else if unmet
        .iter()
        .any(|(_, fate)| matches!(fate, NeedFate::JobRunning | NeedFate::JobUnseen))
    {
        "waiting on a job that is still running"
    } else {
        "cannot start yet"
    }
}

/// `1 row` / `2 rows` - the count the leads above open with.
fn rows_count(n: usize) -> String {
    match n {
        1 => "1 row".to_string(),
        n => format!("{n} rows"),
    }
}

/// The sentence for an unfinished plan with an empty ready set: every row left waits on another,
/// so there is nothing to work on and something to unblock. Saying nothing would read as nothing
/// to do; each extra clause is added only when such a row is here.
fn nothing_can_start(blocked: &[(&TodoItem, Vec<(String, NeedFate)>)]) -> String {
    let lines: Vec<String> = blocked
        .iter()
        .map(|(row, unmet)| format!("  - {}", blocked_line(row, unmet)))
        .collect();
    let any = |fate: fn(&NeedFate) -> bool| {
        blocked
            .iter()
            .any(|(_, unmet)| unmet.iter().any(|(_, f)| fate(f)))
    };
    let a_child_is_waiting = any(|f| matches!(f, NeedFate::ChildRunning(_)));
    let a_job_is_waiting = any(|f| matches!(f, NeedFate::JobRunning | NeedFate::JobUnseen));
    let mut out = String::from(
        "unblock one of these rather than starting something new: finish a row they wait on, or \
         correct a need that names nothing on this board",
    );
    if a_child_is_waiting {
        out.push_str(
            " — and where what is waited on is a CHILD, the look is at the child and not at the \
             plan, because the plan cannot move it",
        );
    }
    if a_job_is_waiting {
        out.push_str(
            " — and where what is waited on is a JOB, there is nothing to unblock and nothing to \
             look at: its completion reaches you as soon as it ends, and the row can start then",
        );
    }
    out.push_str(". A plan where nothing can start is a plan to fix, not a plan to work.");
    format!(
        "[todo check] this turn is finished and NOTHING can start — every item left waits on \
         another:\n{}\n{out}",
        lines.join("\n")
    )
}

// The check names every free head, capped by `FREE_HEADS_NAMED`, and recommends subagents for
// them: free heads are independent in the DAG.

/// The daemon-side half of `todo_write`'s `target`: reaching a child session's board. Built per
/// session with the caller already bound, so it decides everything the safety turns on - that the
/// target is the caller's own child, and the author, which never comes from the call.
pub trait ChildTodos: Send + Sync {
    /// Add or state-update ROWS on the named child's board, authored as the CALLER this
    /// implementation was built for. `Err` is the refusal, written to be shown to the model
    /// as it stands.
    fn upsert_child(
        &self,
        target: &str,
        rows: &[(String, TodoStatus, Vec<TodoNeed>)],
    ) -> Result<Vec<TodoItem>, String>;

    /// Whether `asked` names a child of the CALLER, and its full session id if so: a wait on a
    /// session that is not this one's child is a wait nothing here will ever end. Defaulted to a
    /// refusal, so a resolver that does not know its children says so by name.
    fn own_child(&self, asked: &str) -> Result<String, String> {
        Err(format!(
            "`{asked}` cannot be checked against this session's children — this runtime does not \
             know them"
        ))
    }
}

/// One ask the room took, as the todo tool needs it back: the id the row's edge carries, the room
/// it was asked in, and anything the room said about the target that the model should read now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskMade {
    /// The room's id for the ask - the `seq` of the message that carried the question. It is what
    /// `TodoNeed::Ask` holds and what A's pass matches a settle on.
    pub id: u64,
    /// The room it was asked in, as the room resolved it: `room` is optional in the call, so the
    /// edge records where the question actually went rather than an absent field.
    pub room: String,
    /// The room's own sentence about the target - *"`serenedb` is not connected now"* - when it has
    /// one. Said to the model verbatim; nothing here interprets it.
    pub note: Option<String>,
}

/// The room, as `todo_write`'s `ask` needs it: one question to another session, synchronously,
/// so every refusal reaches the model in the same call. The room refuses a subagent, the operator,
/// an unknown or ambiguous handle and this session, since only it knows the handles on this host.
pub trait AskLink: Send + Sync {
    /// Ask `of` `question`, in `room` or in the room `say` would default to. `Err` is the refusal,
    /// written to be shown to the model as it stands.
    fn ask(&self, of: &str, room: Option<&str>, question: &str) -> Result<AskMade, String>;

    /// The seats this session could ask, as the room's rosters name them: the LABEL a model's words
    /// carry, and the seat ID an ask takes. What an `external` wait is matched against is the label;
    /// what it is asked by is the id. Empty when unknown.
    fn roster(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// No room behind this tool - a runtime built without a daemon, and the sentence it says.
pub struct NoAsks;

impl AskLink for NoAsks {
    fn ask(&self, of: &str, _room: Option<&str>, _question: &str) -> Result<AskMade, String> {
        Err(format!(
            "`{of}` cannot be asked anything: this session has no room, and an ask is carried by \
             one. The box's coordinator is a daemon of its own (`harnessd --room`), and no socket \
             was there when this session opened. The OPERATOR's answer needs no room — `wait_on` \
             with `operator` asks them."
        ))
    }
}

/// The other boards a row may wait on - an external seat's or another session's of this project -
/// as the runtime behind this tool reads them. The store holds both; the words a project is known by
/// are the caller's, because a daemon names a project by the folder it serves and a bridge by the
/// folder in its own handle.
pub trait Boards: Send + Sync {
    /// The board `seat` names. `Err` is the refusal, written to be shown as it stands: a board of
    /// another project, or a store that could not be read.
    fn board_of(&self, seat: &str) -> Result<Board, String>;
}

/// No store behind this tool: a runtime with no daemon and no bridge, where a wait on another board
/// is refused by name rather than written as an edge nothing would ever free.
pub struct NoBoards;

impl Boards for NoBoards {
    fn board_of(&self, seat: &str) -> Result<Board, String> {
        Err(format!(
            "`{seat}` cannot be waited on: this runtime holds no store, and another board is read \
             from one. Only a daemon session or a bridge seat can wait on another board's row."
        ))
    }
}

/// The write tool. Holds the board; the harness holds the same `Arc`.
pub struct TodoWriteTool {
    board: Arc<TodoBoard>,
    /// The daemon's child-board resolver - `None` in a runtime with no daemon behind it, in which
    /// case a `target` write is refused by name rather than quietly aimed at this session's board.
    children: Option<Arc<dyn ChildTodos>>,
    /// The daemon's room link, for the one field that leaves this session: `wait_on`'s `ask`. `None`
    /// in a runtime with no room, and the refusal says so rather than silently not asking.
    asks: Option<Arc<dyn AskLink>>,
    /// The other boards a `todo` wait may name. `None` in a runtime with no store, and the wait is
    /// then refused by name.
    boards: Option<Arc<dyn Boards>>,
    /// `[tools] todo_write_partial`, on by default: a `todos` list with bad ENTRIES in it writes the
    /// good ones and names the bad ones by index, instead of refusing the whole call.
    partial: bool,
}

impl TodoWriteTool {
    pub fn new(board: Arc<TodoBoard>) -> Self {
        TodoWriteTool {
            board,
            children: None,
            asks: None,
            boards: None,
            partial: true,
        }
    }

    /// Seat the tool with a way to reach CHILDREN's boards - the daemon's half of `target`. The
    /// board stays the session's own; nothing here can write it as anybody else.
    pub fn with_children(board: Arc<TodoBoard>, children: Arc<dyn ChildTodos>) -> Self {
        TodoWriteTool {
            board,
            children: Some(children),
            asks: None,
            boards: None,
            partial: true,
        }
    }

    /// Seat the tool with a way to READ the other boards a `todo` wait names - a seat's, another
    /// session's - so an unknown one is refused in the call that writes it. Additive: a runtime
    /// without it refuses the wait by name.
    pub fn with_boards(mut self, boards: Arc<dyn Boards>) -> Self {
        self.boards = Some(boards);
        self
    }

    /// Seat the tool with the session's ROOM: the half that lets a row wait on another session's
    /// answer. Additive, so a runtime with no room keeps asking the operator and nothing else.
    pub fn with_asks(mut self, asks: Arc<dyn AskLink>) -> Self {
        self.asks = Some(asks);
        self
    }

    /// Whether a `todos` list with bad entries in it is written all the same, the good rows landing
    /// and each bad one named by its index (`[tools] todo_write_partial`). `false` is the old rule:
    /// one bad entry refuses the whole call and writes nothing.
    pub fn with_partial(mut self, partial: bool) -> Self {
        self.partial = partial;
        self
    }
}

/// One `wait_on` entry, as the schema states it: the argument's own array, and - cloned, with its
/// own description and no `required` - the `wait_on` a `todos` entry carries. One object, so
/// a key the door takes is a key both spellings have.
fn wait_on_arguments() -> Value {
    json!({
        "type": "array",
        "description": "Edges on rows: `row`, `job`, `child`, `monitor`, `operator`, \
                        `ask`, `external`, `pid`, `queue`, `decision`, `todo`, or `detach: true`. \
                        Send BESIDE `todos`/`update`: one call is one write; an unresolvable \
                        wait writes neither.",
        "items": {
            "type": "object",
            "properties": {
                "content": {"type": "string", "description": "Your row, quoted exactly \
                  as shown."},
                "row": {"type": "string", "description": "Another row of THIS \
                  board, by its exact `content`; unknown names and self-waits are \
                  refused."},
                "job": {"type": "string", "description": "A job handle (`j…`) or its \
                 `job_list` name; on a Claude Code seat, also its background \
                 task id (`b…`, `k…`), quiet until `task_done`."},
                "child": {"type": "string"},
                "monitor": {"type": "string", "description": "A monitor `name`; the \
                 row is quiet until it fires or ends."},
                "external": {"type": "string"},
                "pid": {"type": "integer"},
                "queue": {"type": "string", "description": "A merge-queue row id \
                 (`m-…`) from `queue enqueue`; waits on that branch landing."},
                "decision": {
                    "description": "The operator's VERDICT on a page he reads at his leisure — a \
                     vetting document beside an artifact, where he studies the evidence and writes \
                     verdict and words; `operator` is the immediate question, this is the thorough \
                     one. `\"<artifact>/<key>\"`, or `{\"artifact\": \"…\", \"key\": \"…\"}` / \
                     `{\"artifact\": \"…\", \"keys\": [\"…\"]}` / `{\"artifact\": \"…\", \"group\": \
                     \"…\"}`. Released when EVERY key named holds a verdict; a refusal shows on the \
                     row as soon as it lands.",
                    "oneOf": [{"type": "string"}, {"type": "object"}]
                },
                "todo": {
                    "type": "object",
                    "properties": {
                        "seat": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["seat", "content"]
                },
                "operator": {
                    "type": "object",
                    "properties": {
                        "question": {"type": "string"},
                        "options": {
                            "type": "array",
                            "items": {"type": "string"},
                            "minItems": 2
                        }
                    },
                    "required": ["question", "options"]
                },
                "ask": {
                    "type": "object",
                    "description": "Ask a SESSION and wait on its answer. Only `room` \
                                    `answer`/`decline` releases the row — never chat \
                                    or a timeout; a stopped peer escalates to the \
                                    operator. A repeated question is one ask.",
                    "properties": {
                        "session": {"type": "string", "description": "The peer: a top-level session id or handle on this host. Not a subagent, operator, or yourself."},
                        "room": {"type": "string", "description": "Where to ask; omit for the room `say` would use (project, or `host` with none). The peer must see it."},
                        "question": {"type": "string", "description": "The question in your words, sent as a message to the peer; the row keeps it."}
                    },
                    "required": ["session", "question"]
                },
                "detach": {"type": "boolean"}
            },
            "required": ["content"]
        }
    })
}

impl Tool for TodoWriteTool {
    fn open_plan(&self) -> Option<bool> {
        Some(
            self.board
                .snapshot()
                .iter()
                .any(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress)),
        )
    }

    fn schema(&self) -> ToolSchema {
        // One waiting vocabulary, three spellings: `needs`' kinds (one list, [`NEED_KINDS`]), the
        // top-level `wait_on`, and the `wait_on` an entry carries. The last two are ONE
        // object, so a key the door takes is a key both spellings have.
        let waits = wait_on_arguments();
        let mut entry_waits = waits.clone();
        entry_waits["description"] = json!(
            "What THIS row waits for: the same keys as top-level `wait_on`; preferred, as \
             the wait travels with its row."
        );
        if let Some(items) = entry_waits.get_mut("items").and_then(Value::as_object_mut) {
            // The entry IS its row, so it names no `content` of its own.
            items.remove("required");
        }
        ToolSchema::new(
            "todo_write",
            "Write the session's todo list: one row per step, in order, the step being worked \
             on marked `in_progress` and finished ones `completed`. Send the WHOLE list every \
             time — an omitted row STAYS on the board, and only the operator removes one: \
             mark it `completed` to retire. A row with the same trimmed text moves in place \
             with its edges; a new one adds a row; `update` changes one row without \
             resending the list.\n\n\
             Rows the OPERATOR wrote are theirs, not work you are asked for; a postponed row \
             comes back `[p]`, and `postponed` is not a status you may send.\n\n\
             Length is never refused; a row over 4096 bytes, or a write past 256 open rows, is \
             refused. A row repeating an OPEN row is refused and names it: restate it with \
             `update` or attach its wait with `wait_on`.\n\n\
             A row may WAIT inside its own `wait_on` on another row, a child, a job, a monitor, \
             a queue row, another board's row (`todo`) or the operator's answer (`needs`); a \
             top-level `wait_on` is for a row already on the board. An operator wait is a card: \
             the person chooses, answers, or abstains — an abstention is an answer, so proceed \
             and state the assumption you proceed on. `wait_on`'s `ask` asks another session \
             the same way, in a room.",
            json!({
                "type": "object",
                "properties": {
                    "operator": {
                        "type": "array",
                        "description": "Rows the OPERATOR wrote: quote `content` exactly; \
                                        `status` is the only state you change. Never \
                                        adds or removes a row.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string"},
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                }
                            },
                            "required": ["content", "status"]
                        }
                    },
                    "update": {
                        "type": "array",
                        "description": "ONE OR MORE OF YOUR OWN ROWS, by exact `content`. \
                                        Status only; never adds or removes a row. Put \
                                        an edge on with `wait_on` beside it in the same \
                                        call.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string"},
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                }
                            },
                            "required": ["content", "status"]
                        }
                    },
                    "todos": {
                        "type": "array",
                        "description": "Your plan, in order; an entry may carry its own \
                                        `wait_on`. With `target`, upserts your rows on \
                                        that child's board, never replaces.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {
                                    "type": "string",
                                    "description": "The step as a TITLE; put text worth \
                                                    reading whole after ` — ` as the detail \
                                                    the pane draws after the title. Stored \
                                                    exactly as written, to 4096 bytes."
                                },
                                "status": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "completed"]
                                },
                                "wait_on": entry_waits,
                                "needs": {
                                    "type": "array",
                                    // The tagged forms below are objects, and a
                                    // schema of strings only is one a constrained model cannot
                                    // emit them under.
                                    "items": {"anyOf": [
                                        {"type": "string"},
                                        {"type": "object", "properties": {
                                            "kind": {"type": "string", "enum": NEED_KINDS.as_slice()},
                                            "name": {"type": "string"},
                                            "content": {"type": "string"},
                                            "id": {"type": "string"},
                                            "handle": {"type": "string"},
                                            "what": {"type": "string"},
                                            "seat": {"type": "string"},
                                            "pid": {"type": "integer"},
                                            "question": {"type": "string"},
                                            "options": {"type": "array", "items": {"type": "string"}}
                                        }, "required": ["kind"]}
                                    ]},
                                    "description": "What this row waits for: a plain string \
                                                    is another row's exact `content`; a tagged \
                                                    object names `child` (`id`), `job` \
                                                    (`handle`), `monitor` (`name`), `operator` \
                                                    (`question`, `options` >=2), `external` \
                                                    (`what`), `pid` (`pid`), `queue` (`id`), \
                                                    `decision` (`artifact` + `key`/`keys`/\
                                                    `group`) or `todo` (`seat`, `content`). \
                                                    Naming nothing is ready at once; unknown or \
                                                    ambiguous names block and are reported. \
                                                    `ask` is not spellable here."
                                }
                            },
                            "required": ["content", "status"]
                        }
                    },
                    "wait_on": waits,
                    "target": {
                        "type": "string",
                        "description": "A child's board instead of your own, by the \
                                        `task` id: upserts your rows there, never \
                                        replaces; its own rows, the operator's and \
                                        others' stay untouched."
                    },
                    "task_done": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Background tasks of YOUR OWN that ended, by id (`b…`, \
                                        `k…`) from a Claude Code seat. Their waits come off the \
                                        rows and those rows are re-asked; rides with `update` in \
                                        one write."
                    }
                },
                "required": []
            }),
            Access::Session,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        // The session's job table, read once: `wait_on` checks a handle against it and a `job`
        // need in `todos` is resolved through it - the same rule both ways.
        let jobs = ctx.backend.processes().map(|host| host.jobs());
        self.write(args, jobs.as_ref().map(|t| t as &dyn JobTable))
    }
}

/// The read tool: the same board, drawn whole, and nothing else. A session's only door to its plan
/// was `todo_write`, whose shortest answer is a write - so a model that wanted to LOOK had to send
/// something, and an empty list was refused as an attempt to clear the board it was asking about.
pub struct TodoReadTool {
    board: Arc<TodoBoard>,
}

impl TodoReadTool {
    pub fn new(board: Arc<TodoBoard>) -> Self {
        TodoReadTool { board }
    }
}

impl Tool for TodoReadTool {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "todo_read",
            "Read this session's todo board: every row with its state, who wrote it and what it \
             waits for, and one count line. Read-only - it writes nothing, so it is always safe to \
             call, and it is the way to see the board. Rows marked `the operator's` are theirs: \
             `todo_write`'s `operator` changes their state and nothing else does.",
            json!({
                "type": "object",
                "properties": {},
                "required": []
            }),
            Access::Read,
        )
    }

    fn invoke(&self, _ctx: &mut InvokeCtx<'_>, _args: &Value) -> Invocation {
        Invocation::ok(render_reading(&self.board.snapshot()))
    }
}

impl TodoWriteTool {
    /// The whole of `todo_write`, over a job table in hand - `invoke` is this with the
    /// session's own table. A parameter rather than a read, as [`Self::wait_on`]'s is, so the
    /// rules that read the table are assertable without a cgroup tree.
    #[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
    pub fn write(&self, args: &Value, jobs: Option<&dyn JobTable>) -> Invocation {
        // An unknown top-level field is refused by name: three of these fields are easy to confuse
        // and `target` aims at another session's board, so a field silently ignored is how a wrong
        // write becomes a quiet one.
        if let Some(obj) = args.as_object() {
            for key in obj.keys() {
                if !matches!(
                    key.as_str(),
                    "todos" | "update" | "operator" | "target" | "wait_on" | "task_done"
                ) {
                    return Invocation::failed(
                        format!("`{key}` is not an argument of `todo_write`"),
                        "nothing was written. The arguments are `todos` (the whole list), \
                         `update` (one of YOUR rows, quoted), `operator` (one of the OPERATOR's \
                         rows, quoted), `target` (a child's board), `wait_on` (rows already on \
                         the board, quoted, that wait on another row, a `job`, a `child`, a \
                         `monitor`, the `operator`'s answer, another session's answer through \
                         `ask`, a row on another board through `todo`, a merge-queue row through \
                         `queue`, the operator's verdict on a page through `decision`, an \
                         `external` thing you name, a `pid`, or `detach: true` to \
                         take the waits off) and `task_done` (the background tasks of a seat's own \
                         that ended, by id).",
                    );
                }
            }
        }
        // `wait_on` climbs on the board in the SAME write as `todos` and `update`, which is the whole
        // point: a call that marks a row in progress and attaches the wait it is in progress FOR is
        // one transaction, so no reader sees the status without the edge and a crash cannot keep one
        // and lose the other. `target` is the one field it does not ride with - a wait is an edge on
        // THIS board's rows, and `target` writes a child's.
        if args.get("wait_on").is_some() && args.get("target").is_some() {
            return Invocation::failed(
                "`wait_on` and `target` do not mix".to_string(),
                "nothing was written. `wait_on` puts an edge on a row of YOUR board, and \
                 `target` writes your rows onto a CHILD's board — one call, one board. Send them \
                 separately."
                    .to_string(),
            );
        }
        // `task_done` frees rows of THIS board, so it does not ride with `target` either. Parsed
        // before anything moves and applied after the write: a call refused further down has then
        // recorded no ending (`tasks_done`, below).
        if args.get("task_done").is_some() && args.get("target").is_some() {
            return Invocation::failed(
                "`task_done` and `target` do not mix".to_string(),
                "nothing was written. `task_done` reports a task of this seat's own and frees \
                 the rows of THIS board that waited on it; `target` writes your rows onto a CHILD's \
                 board — one call, one board. Send them separately."
                    .to_string(),
            );
        }
        let done = match args.get("task_done") {
            Some(v) => match parse_task_done(v, jobs) {
                Ok(ids) => ids,
                Err(inv) => return inv,
            },
            None => Vec::new(),
        };
        // A MISSING `todos` IS NOT A MISSING ARGUMENT ANY MORE. `update` and `operator` name a
        // row on their own, which is the whole point of `update`; what is refused is a call that
        // names no row by ANY of the three - see the block below the target path.
        //
        // A partial write (`[tools] todo_write_partial`, on) answers with the rows that are good
        // and the entries that were not; the bad ones are collected here and said at the end.
        let (parsed, dropped) = match args.get("todos").and_then(|v| v.as_array()) {
            Some(list) => match parse_rows(list, self.partial) {
                Ok(p) => p,
                Err(bad) => return Invocation::failed(bad.reason, bad.why),
            },
            None => (ParsedRows::default(), Vec::new()),
        };
        let ParsedRows { rows, inner } = parsed;
        let mut rows = rows;
        if !dropped.is_empty() && rows.is_empty() {
            // Nothing landed, so there is no partial write to answer for: one bad entry is the
            // refusal it always was, and a list whose EVERY entry was refused says so by count.
            let [only] = dropped.as_slice() else {
                return Invocation::failed(
                    format!(
                        "every one of your {} `todos` entries was refused: {}",
                        dropped.len(),
                        dropped[0].reason
                    ),
                    dropped_said(&dropped),
                );
            };
            return Invocation::failed(only.reason.clone(), only.why.clone());
        }
        // An inner `wait_on` is an edge on THIS board's row, so `target` refuses it by the same
        // rule the top-level argument is refused by: one call, one board.
        if !inner.is_empty() && args.get("target").is_some() {
            return Invocation::failed(
                "`target` and an entry's `wait_on` do not mix".to_string(),
                "nothing was written. `wait_on` puts an edge on a row of YOUR board, and \
                 `target` writes your rows onto a CHILD's board — one call, one board. Send them \
                 separately."
                    .to_string(),
            );
        }
        // The target path runs before anything of this session's own moves and never reaches
        // `board` at all: everything below is this board's two-author contract, and none of it may
        // leak across sessions.
        if let Some(target) = args.get("target") {
            let refused = |what: String, why: &str| {
                Invocation::failed(
                    what,
                    "nothing was written — not on any board. ".to_string() + why,
                )
            };
            let Some(target) = target.as_str() else {
                return refused(
                    "`target` needs to be a session id".into(),
                    "send `target` as the child's session id — full, or the short `…tail` form the \
                     subagent pane shows — or leave it out to write your own board.",
                );
            };
            // One call, one board: `operator` and `update` move a row here, `target` writes onto a
            // child's, so either beside `target` is a wrong write waiting to happen.
            for field in ["operator", "update"] {
                if let Some(given) = args.get(field) {
                    return refused(
                        format!(
                            "`target` and `{field}` do not mix: this call named a child \
                             (`{target}`) and a `{field}` block ({given})"
                        ),
                        &format!(
                            "`{field}` moves a row on YOUR board; `target` writes your rows onto \
                             a CHILD's board. One call, one board — send them separately."
                        ),
                    );
                }
            }
            if rows.is_empty() {
                return refused(
                    "`todos` is empty and `target` names a child".into(),
                    "on a child's board your rows are ADDED or state-updated, never replaced, so \
                     an empty list has nothing to say — and there is no delete to mean by it. Name \
                     the rows you are adding, or mark one you already wrote there `completed`.",
                );
            }
            let Some(children) = &self.children else {
                return refused(
                    format!(
                        "`target` was given (`{target}`) but this session has no children's boards to address"
                    ),
                    "this runtime seats `todo_write` without a child-board resolver — a standalone \
                     or test runtime. Leave `target` out: the call writes your own board.",
                );
            };
            return match children.upsert_child(target, &rows) {
                // The resolver is built per session with the caller already bound, which is why
                // the author never comes from the wire - see `ChildTodos::upsert_child`'s doc.
                Ok(child_board) => Invocation::ok(format!(
                    "written onto {target}'s board as `Parent <your session id>` — your rows were \
                     added or state-updated as yours; the child's rows, the operator's rows and \
                     every other author's are untouched, and nothing was deleted.\n\n{}",
                    render(&child_board),
                )),
                Err(why) => Invocation::failed(
                    format!("`{target}` was not written: {why}"),
                    format!(
                        "a `target` must be a session THIS session spawned with `task`, and the rows \
                         you send are board rows of at most {TODO_ROW_MAX_BYTES} bytes. Quote one \
                         of your children — the subagent pane (`ctrl-g`) and `task_result` list \
                         them — or leave `target` out to write your own board."
                    ),
                ),
            };
        }
        // The resource bounds are here and not in `upsert_model` because this call is all or
        // nothing: a list refused after both halves moved would leave them drifted. `before` is read
        // above the moves - and above the resolves, because a `job` need's ending is compared with
        // the edges the row already carries - and a `job` name or a child's slug is resolved to the
        // id readers key on.
        let before = self.board.model_snapshot();
        // And the WHOLE board as it stands above, so an `operator` move can be told apart from a
        // row that already said its state (`before` is the model's half only).
        let before_all = self.board.snapshot();
        if let Err(inv) = resolve_child_needs(&mut rows, self.children.as_deref(), jobs) {
            return inv;
        }
        let ended_needs = match resolve_job_needs(&mut rows, jobs, &before) {
            Ok(notes) => notes,
            Err(inv) => return inv,
        };
        // And a wait on ANOTHER board is read now, in this call, so a name or a row this project has
        // not got costs nothing and is said by name rather than stored as an edge nothing frees.
        if let Err(inv) = resolve_seat_needs(&mut rows, self.boards.as_deref()) {
            return inv;
        }
        if let Err(why) = check_rows(&before, &rows) {
            return Invocation::failed(format!("nothing was written: {why}"), rows_why());
        }
        // A whole list that rewords one of the model's open rows and leaves the old words out is an
        // edit: the row is renamed in place, so the gate below does not refuse it as a copy.
        let renames = if args.get("todos").is_some() {
            list_renames(&before_all, &rows)
        } else {
            Vec::new()
        };
        // A reworded row that names no wait of its own keeps the waits it had.
        for (old, new) in &renames {
            let kept = before_all
                .iter()
                .find(|t| t.content.trim() == old.trim())
                .map(|t| t.needs.clone())
                .unwrap_or_default();
            if let Some(row) = rows.iter_mut().find(|(c, _, _)| c == new)
                && row.2.is_empty()
            {
                row.2 = kept;
            }
        }
        // The near-duplicate gate reads the WHOLE board, operator rows included: a new row
        // that repeats an open one is refused, naming it, before anything moves.
        if let Some(inv) = near_dup_refusal(&before_all, &rows, &renames) {
            return inv;
        }
        let updates = match parse_moves(args.get("update"), "update") {
            Ok(v) => v,
            Err(inv) => return inv,
        };
        let ops = match parse_moves(args.get("operator"), "operator") {
            Ok(v) => v,
            Err(inv) => return inv,
        };
        // The waits are resolved - handles, children, other boards, room asks - before anything is
        // written, so a call that carries both halves is refused whole when either half cannot be.
        // The list is the top-level one PLUS every `wait_on` written inside its own entry, so both
        // spellings ride the same checks and the same one write.
        let top: Vec<Value> = match args.get("wait_on") {
            None => Vec::new(),
            Some(v) => match v.as_array() {
                Some(list) => list.to_vec(),
                // A top-level `wait_on` that is not a list is that argument's own refusal, whatever
                // the entries carry.
                None => match self.parse_waits(v, jobs) {
                    Ok(_) => unreachable!("a value that is not a list is refused above"),
                    Err(inv) => return inv,
                },
            },
        };
        // What each entry says for, so a refusal names its own row when the entry came from inside one.
        let mut list = top;
        let mut said: Vec<Option<String>> = vec![None; list.len()];
        for w in &inner {
            said.push(Some(w.row.clone()));
            list.push(w.entry.clone());
        }
        // An empty top-level list is still a call that carried the argument, and its refusal
        // ("`wait_on` is empty") is that argument's, so the test is the argument and not the list.
        let attached = if args.get("wait_on").is_none() && inner.is_empty() {
            None
        } else {
            match self.parse_waits_list(&list, &said, jobs) {
                Ok(w) => Some(w),
                Err(inv) => return inv,
            }
        };
        // A call that names no row by any field is refused: an empty `todos` once meant clear
        // the board, and with no delete it means nothing, so it must not read as something done.
        if rows.is_empty()
            && updates.is_empty()
            && ops.is_empty()
            && attached.is_none()
            && done.is_empty()
        {
            return Invocation::failed(
                "this call names no rows — `todo_read` shows the board; to retire a row, mark it \
                 done",
                "nothing was written: `todo_read` shows the board as it stands. `todos` is the \
                 whole list, `update` moves one of YOUR rows by quoting it, `operator` moves one of \
                 the operator's. Send one of the three — and to retire a row, mark it `completed` \
                 rather than leaving it out.",
            );
        }
        // ONE WRITE for everything this session can settle on its own (see `TodoBoard::write`).
        // The ASK's edge cannot ride it - its id is the room's - so it is the second write below.
        //
        // The board is HELD for the rest of this call, so a plan check cannot read the gap between
        // a row's move and its ask's edge. The guard is spent when this call returns, every way.
        let _held = self.board.hold_write();
        let mut moved = match self.board.write(&Changes {
            list: Some(&rows),
            mine: &updates,
            theirs: &ops,
            waits: attached.as_ref().map_or(&[], |w| w.plan.as_slice()),
            renames: &renames,
        }) {
            Ok(moved) => moved,
            Err(why) => {
                return Invocation::failed(
                    format!("nothing was written: {why}"),
                    "nothing was written — not the operator's rows, not your own rows, not \
                     your list and not a wait. Quote a row's `content` exactly as the list below \
                     shows it, or leave the field out.",
                );
            }
        };
        // AND THEN THE ROOM, if this call asked anything: the asks are the one part that leaves
        // this session, and they go after the write so a row that lands is not left waiting on a
        // question nobody asked, and a refused ask leaves nothing standing in the room. See
        // `post_asks` on the order both ways round.
        let mut attached = attached;
        let wrote = moved.any();
        let posted = match attached.as_mut() {
            Some(a) if !a.pending.is_empty() => {
                match self.post_asks(&a.pending, wrote, &mut a.room_said) {
                    Ok(posted) => Some(posted),
                    Err(inv) => return inv,
                }
            }
            _ => None,
        };
        if let Some(posted) = posted {
            moved.waits_mine += posted.waits_mine;
            moved.waits_theirs += posted.waits_theirs;
        }
        // AND THEN THE SEAT'S OWN REPORT, if it made one: the ended tasks are recorded, so a later
        // wait on one is refused as over, and every `job` edge naming one comes off the open rows.
        // The daemon's sweep frees a job's rows the same way; a seat's task has no sweep but the seat.
        let tasks_done = (!done.is_empty()).then(|| {
            let table = jobs.expect("parse_task_done refused a table with no seat tasks");
            let ended = table.end_tasks(&done);
            let freed: Vec<&str> = ended
                .iter()
                .filter(|e| e.was_open)
                .map(|e| e.id.as_str())
                .collect();
            let resolved = if freed.is_empty() {
                Vec::new()
            } else {
                self.board.resolve_waits(
                    |need| match need {
                        TodoNeed::Job { handle } if freed.contains(&handle.as_str()) => {
                            Some(format!("task {handle} ended (you reported it done)"))
                        }
                        _ => None,
                    },
                    |_| None,
                )
            };
            (ended, resolved)
        });
        // What this call started with, so the reply can say which rows it did not remove - only
        // when `todos` was sent, since a call that names one row never said what the list is.
        let list_sent = args.get("todos").and_then(|v| v.as_array()).is_some();
        let omitted: Vec<String> = if list_sent {
            before
                .iter()
                .filter(|t| !rows.iter().any(|(c, _, _)| c.trim() == t.content.trim()))
                .map(|t| t.content.clone())
                .collect()
        } else {
            Vec::new()
        };
        // The rows THIS call changed - the ones `todos` made new or moved to a state or a
        // wait the board did not have, the ones `update`/`operator` moved, and the ones this call
        // put a wait on. The ask's row is one of them, and its edge is not on `plan` - the id is
        // the room's - so it is named here. The rest of the board is counted, not listed: reading
        // it back made a long plan cost a thousand bytes per update.
        let board = self.board.snapshot();
        let moved_vs = |content: &str, status: &TodoStatus, prev: &[TodoItem]| -> bool {
            prev.iter()
                .find(|t| t.content.trim() == content.trim())
                .is_none_or(|old| old.status != *status)
        };
        let mut changed_names: Vec<String> = Vec::new();
        let mark = |name: &str, changed: &mut Vec<String>| {
            let name = name.trim().to_string();
            if !changed.contains(&name) && board.iter().any(|t| t.content.trim() == name) {
                changed.push(name);
            }
        };
        for (content, status, needs) in &rows {
            match before.iter().find(|t| t.content.trim() == content.trim()) {
                None => mark(content, &mut changed_names),
                Some(old) if old.status != *status || old.needs.as_slice() != needs.as_slice() => {
                    mark(content, &mut changed_names)
                }
                Some(_) => {}
            }
        }
        for (content, status) in &updates {
            if moved_vs(content, status, &before) {
                mark(content, &mut changed_names);
            }
        }
        for (content, status) in &ops {
            if moved_vs(content, status, &before_all) {
                mark(content, &mut changed_names);
            }
        }
        if let Some(attached) = &attached {
            for (content, _) in &attached.plan {
                mark(content, &mut changed_names);
            }
            for ask in &attached.pending {
                mark(&ask.content, &mut changed_names);
            }
        }
        let changed: Vec<&TodoItem> = board
            .iter()
            .filter(|t| changed_names.iter().any(|c| *c == t.content.trim()))
            .collect();
        let mut out = render_answer(&board, &changed);
        if let Some((ended, resolved)) = &tasks_done {
            out.push('\n');
            out.push_str(&resolved_waits_note(resolved));
            let freed: Vec<&str> = resolved.iter().map(|r| r.handle.as_str()).collect();
            // An id nothing waited on is still the seat's word, and still recorded: said so the
            // model knows a later wait on it is refused as over.
            for end in ended.iter().filter(|e| !freed.contains(&e.id.as_str())) {
                out.push_str(&format!(
                    "`{}` is recorded as ended; no row of this board waits on it.\n",
                    end.id
                ));
            }
            if !resolved.is_empty() {
                out.push_str(
                    "The rows a wait came off are the check's again: asked about once it is due, \
                     like any row that waits on nothing.\n",
                );
            }
        }
        // The left-out warning rides a `todos` call that omitted rows still OPEN, and it is
        // said ONCE per session - finished rows are the history, not work the caller "meant to
        // keep", and a warning every call is noise the model learns to skip. The right is taken
        // only when there is an open row to name, so a call that omits only finished rows leaves
        // it unspent for a later one.
        if list_sent {
            let open: Vec<&String> = omitted
                .iter()
                .filter(|content| {
                    before.iter().any(|t| {
                        t.content.trim() == content.trim()
                            && matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress)
                    })
                })
                .collect();
            if !open.is_empty() && self.board.take_left_out_warning() {
                out.push_str(&format!(
                    "\n{} of your open rows were left out of this `todos` call and are still on \
                     the board: {}. Nothing here removes a row — mark one `completed` when it is \
                     done, and say in your reply when you are dropping a line of work.\n",
                    open.len(),
                    some_rows(
                        open.iter().map(|c| (String::new(), c.as_str(), true)),
                        "",
                        3
                    )
                ));
            }
        }
        // The waits this same call attached, in the words `wait_on` alone would have used - and the
        // same sentences, so a model that sent both reads one answer rather than two.
        if let Some(attached) = &attached {
            out.push_str(&waits_said(
                &self.board,
                &attached.plan,
                !attached.pending.is_empty(),
                moved.waits_mine,
                moved.waits_theirs,
                &attached.steered,
                &attached.room_said,
            ));
            for note in &attached.ended {
                out.push_str(&format!("{note}\n"));
            }
        }
        for note in &ended_needs {
            out.push_str(&format!("{note}\n"));
        }
        // A partial write says what did NOT land, last: it is the model's next step, and a row
        // refused for a bad `status` has to be resolvable against the board it is not on.
        if !dropped.is_empty() {
            out.push_str(&dropped_said(&dropped));
        }
        Invocation::ok(out)
    }
}

/// What an `external` wait turns out to be, before anything is asked in a room.
enum Steered {
    /// The wait as it stands, and the sentence the reply says about it.
    Settled(Wait, String),
    /// A seat the room knows: the ask is posted after the board write, and a room that refuses it
    /// leaves the row waiting on the words the model gave.
    Ask { of: String, because: String },
}

impl TodoWriteTool {
    /// An `external` wait as it is written, before anything is asked: one that names a seat on the
    /// roster becomes an ask of it, one that names the operator becomes an operator question, and
    /// the rest stay external with their quiet window starting now. The sentence says which, for the
    /// result - and an ask is NOT made here, because the room is the call's one side effect and it
    /// goes after the board write (see [`TodoWriteTool::post_asks`]).
    fn steer_external(&self, what: &str, roster: &[(String, String)]) -> Steered {
        let external = || {
            Wait::On(TodoNeed::External {
                what: what.to_string(),
                since_ms: Some(RunningJobs::none().now_ms()),
            })
        };
        match external_names(what, roster) {
            Some(Named::Seat { label, id }) => {
                if self.asks.is_none() {
                    return Steered::Settled(
                        external(),
                        format!(
                            "the `external` names `{label}`, a room seat, but this session has no \
                             room to ask it in, so it stays external"
                        ),
                    );
                }
                // The ask carries the ID: the room refuses a label with the id it means, so an ask
                // of the name would come back as a refusal instead of a wait.
                Steered::Ask {
                    because: format!(
                        "the `external` names `{label}`, a room seat letibot can track, so it \
                         became an `ask` of `{id}`"
                    ),
                    of: id,
                }
            }
            Some(Named::Operator) => Steered::Settled(
                Wait::On(TodoNeed::Operator {
                    question: what.to_string(),
                    options: STEERED_OPTIONS.iter().map(|o| o.to_string()).collect(),
                }),
                format!(
                    "the `external` names the operator, so it became an `operator` wait: their \
                     heads show it as a question with the options {}, and the answer reaches you \
                     when they give it",
                    STEERED_OPTIONS
                        .iter()
                        .map(|o| format!("`{o}`"))
                        .collect::<Vec<_>>()
                        .join(" and ")
                ),
            ),
            None => Steered::Settled(
                external(),
                format!(
                    "the wait stays `external`, quiet for {}",
                    human_gap(EXTERNAL_QUIET)
                ),
            ),
        }
    }

    /// The sentence `wait_on`'s refusals shape a wait with - shared by the argument's own two
    /// refusals and by every entry's, which is why it is one sentence and not two spellings.
    fn wait_shape() -> String {
        "`wait_on` is a list of {\"content\": \"<the row, quoted exactly>\", \"job\": \"<a \
             handle or name `job_list` prints, or a task of your own by its id, `b…` or \
             `k…`>\"}, or \"row\": \"<another row of this board, by its exact \
             content>\" in place of `job`, or \"child\": \"<a session id `task` handed back, or \
             its slug>\" in place of `job`, or \"monitor\": \"<the name a monitor was armed \
             under>\" in place of `job`, or \"operator\": {\"question\": \"…\", \
             \"options\": [\"…\", \"…\"]} \
             to wait on the operator's answer, or \"ask\": {\"session\": \"<another \
             session>\", \"room\": \"<a room, optional>\", \"question\": \"…\"} to wait on \
             another session's answer, \"todo\": {\"seat\": \"lab2x1/cc-…\", \"content\": \
             \"…\"} for a row on another board, \"queue\": \"<the m-… id `queue enqueue` \
             answered>\" for a landing, \"decision\": \"<artifact>/<key>\" (or \
             {\"artifact\": \"…\", \"key\": \"…\" | \"keys\": [\"…\"] | \"group\": \"…\"}) for the \
             operator's verdict on a page, \"external\": \"<what the row waits on, in your own \
             words>\" for something outside this machine that nothing here can watch, or \
             \"pid\": <a process id on this host> to wait on it exiting, or \"detach\": true \
             to take the row's waits off."
            .to_string()
    }

    /// The `wait_on` argument, parsed and checked against the world but NOT applied: the edges, the
    /// asks the room has not been given yet, and the two lists of things to say about them (the
    /// `external`s that were steered, and what the room said about the `ask`s it took). Parsing apart
    /// from writing is what lets one call carry a row's status and its wait in one transaction - the
    /// edges are resolved here, and land [`TodoBoard::write`]'s one write with the status - and is
    /// also why an `ask` is only COLLECTED here: the room is a side effect, and it is posted by
    /// [`TodoWriteTool::post_asks`] once the board holds the call (see that fn for the order and
    /// why).
    #[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
    fn parse_waits(&self, v: &Value, jobs: Option<&dyn JobTable>) -> Result<Waits, Invocation> {
        let refused = |what: String, why: String| {
            Err(Invocation::failed(
                what,
                format!("nothing was written. {why}"),
            ))
        };
        let Some(list) = v.as_array() else {
            return refused("`wait_on` needs to be a list".into(), Self::wait_shape());
        };
        if list.is_empty() {
            return refused("`wait_on` is empty".into(), Self::wait_shape());
        }
        let none: Vec<Option<String>> = vec![None; list.len()];
        self.parse_waits_list(list, &none, jobs)
    }

    /// The entries [`TodoWriteTool::parse_waits`] read, from either spelling of the argument: the
    /// top-level list, and every `wait_on` written inside its own `todos` entry (normalized to the
    /// same shape, carrying that row's `content`). `said` names, per entry, the row it came from -
    /// which is what lets a refusal name that row instead of a number with nothing to it.
    #[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
    fn parse_waits_list(
        &self,
        list: &[Value],
        said: &[Option<String>],
        jobs: Option<&dyn JobTable>,
    ) -> Result<Waits, Invocation> {
        let refused = |what: String, why: String| {
            Err(Invocation::failed(
                what,
                format!("nothing was written. {why}"),
            ))
        };
        let shape = Self::wait_shape;
        let mut plan: Vec<(String, Wait)> = Vec::with_capacity(list.len());
        // The asks this call makes: collected here and POSTED after the board write, because the
        // room is the call's one side effect and the row has to be durable first.
        let mut pending: Vec<PendingAsk> = Vec::new();
        // What the room says about the asks it took is collected by `post_asks`, after the write.
        let room_said: Vec<String> = Vec::new();
        // What each `external` became, said back so the model knows which wait its row carries.
        let mut steered: Vec<String> = Vec::new();
        let mut ended: Vec<String> = Vec::new();
        let mut roster: Option<Vec<(String, String)>> = None;
        for (i, entry) in list.iter().enumerate() {
            // What this entry is called in a refusal: `3` from the top-level `wait_on`, and
            // `3 of row "…"` when it came from inside a `todos` entry - the row a caller can find,
            // rather than a position in a list it never sent.
            let n = match said.get(i).and_then(|r| r.as_deref()) {
                Some(row) => format!("{} of row \"{row}\"", i + 1),
                None => (i + 1).to_string(),
            };
            let Some(obj) = entry.as_object() else {
                return refused(format!("wait_on entry {n} is not an object"), shape());
            };
            for key in obj.keys() {
                if !is_wait_on_key(key) {
                    return refused(
                        format!("wait_on entry {n} has an unknown field `{key}`"),
                        shape(),
                    );
                }
            }
            let Some(content) = obj.get("content").and_then(|c| c.as_str()) else {
                return refused(format!("wait_on entry {n} has no `content`"), shape());
            };
            // Every key the entry carries that is a WAIT - `content` is its row, and every other
            // key was just checked against [`NEED_KINDS`]. Derived, so a wait this build learns is
            // a wait this sentence offers.
            let said: Vec<&str> = obj
                .keys()
                .map(String::as_str)
                .filter(|k| *k != "content")
                .collect();
            let [which] = said.as_slice() else {
                let keys = NEED_KINDS
                    .iter()
                    .copied()
                    .chain(std::iter::once(ASK_KIND))
                    .chain(std::iter::once("detach"))
                    .map(|k| format!("`{k}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return refused(
                    format!(
                        "wait_on entry {n} names {} of {keys} - one entry, one wait",
                        said.len()
                    ),
                    "each entry says exactly ONE thing about its row: another row of this \
                     board it waits on, the job it waits on, the child it waits on, the monitor \
                     it waits on by name, the question it waits on the operator for, the \
                     question it asks another session, what it waits on outside this machine, \
                     the process it waits on, a row on ANOTHER board, the merge-queue row whose \
                     landing it waits on, the operator's verdict on a page, or `\"detach\": true`. \
                     Send two entries for two \
                     waits."
                        .into(),
                );
            };
            let wait = match *which {
                "detach" => {
                    if obj.get("detach") != Some(&Value::Bool(true)) {
                        return refused(
                            format!("wait_on entry {n} has a `detach` that is not `true`"),
                            shape(),
                        );
                    }
                    Wait::Detach
                }
                // Something outside the machine, in the caller's own words: no handle to resolve and
                // no snapshot to resolve it against - the row is quiet until it moves.
                "external" => match obj.get("external").and_then(|w| w.as_str()) {
                    Some(what) if !what.trim().is_empty() => {
                        let what = what.trim();
                        let roster = roster.get_or_insert_with(|| {
                            self.asks.as_ref().map(|l| l.roster()).unwrap_or_default()
                        });
                        match self.steer_external(what, roster) {
                            Steered::Settled(wait, note) => {
                                steered.push(format!("`{}`: {note}", content.trim()));
                                wait
                            }
                            // A seat the room knows: what the row waits on is the ask's to say, so
                            // the edge goes on with the id the room hands back - after the write.
                            Steered::Ask { of, because } => {
                                pending.push(PendingAsk {
                                    content: content.to_string(),
                                    of,
                                    room: None,
                                    question: what.to_string(),
                                    because: Some(because),
                                    or_external: Some(what.to_string()),
                                });
                                continue;
                            }
                        }
                    }
                    _ => {
                        return refused(
                            format!("wait_on entry {n}'s `external` names nothing"),
                            "an `external` wait says WHAT outside this machine the row waits on, \
                             in your own words — a review on a forge, a deploy, a person's other \
                             tool. Nothing here can watch it, so the check stays quiet on the row \
                             for a bounded window and then asks about it again."
                                .into(),
                        );
                    }
                },
                // A process on this host, by its number: nothing in this runtime started it, so
                // the only fact there is is the process table - and the start time read here is
                // what keeps a reused pid out of it.
                "pid" => match obj.get("pid").and_then(|p| p.as_u64()) {
                    Some(pid) => match pid_need(pid, None, &format!("wait_on entry {n}'s `pid`")) {
                        Ok(need) => Wait::On(need),
                        Err((what, why)) => return refused(what, why),
                    },
                    None => {
                        return refused(
                            format!("wait_on entry {n}'s `pid` is not a number"),
                            shape(),
                        );
                    }
                },
                // A row on ANOTHER board: `{"seat": …, "content": …}`, the same two words as the
                // need's own shape. The board is read here, so a name this project has not got is
                // refused in the call that writes the wait.
                "todo" => {
                    let t = obj.get("todo");
                    let seat = t
                        .and_then(|t| t.get("seat"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");
                    let want = t
                        .and_then(|t| t.get("content"))
                        .and_then(|c| c.as_str())
                        .unwrap_or("");
                    let need = match other_board(seat, want) {
                        Ok(need) => need,
                        Err(why) => {
                            return refused(
                                format!("wait_on entry {n}'s `todo` is refused: {why}"),
                                OTHER_BOARD_SHAPE.into(),
                            );
                        }
                    };
                    let Some(boards) = self.boards.as_deref() else {
                        return refused(
                            format!(
                                "`{seat}` cannot be waited on: this runtime holds no store to \
                                 read another board from"
                            ),
                            OTHER_BOARD_SHAPE.into(),
                        );
                    };
                    match boards.board_of(seat) {
                        Ok(Board::Rows(rows)) => match check_wait(&rows, want) {
                            Ok(()) => {}
                            Err(why) => {
                                return refused(
                                    format!("`{seat}` cannot be waited on — {why}"),
                                    OTHER_BOARD_SHAPE.into(),
                                );
                            }
                        },
                        Ok(Board::Unknown(why)) => {
                            return refused(
                                format!("`{seat}` cannot be waited on — {why}"),
                                OTHER_BOARD_SHAPE.into(),
                            );
                        }
                        Err(why) => {
                            return refused(
                                format!("`{seat}` was not read: {why}"),
                                OTHER_BOARD_SHAPE.into(),
                            );
                        }
                    }
                    Wait::On(need)
                }
                // Another row of THIS board, named by its exact content - the key a `needs` row
                // is matched on, restated as a wait. Checked here, against the board as this call
                // found it: a name that matches no row is refused in the call that writes the
                // wait, and a row that would wait its own way back is refused before anything is
                // written. A row this same call creates is a `needs`, not this: `wait_on` attaches
                // to a row already on the board.
                "row" => {
                    let target = obj
                        .get("row")
                        .and_then(|r| r.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let own = content.trim();
                    if target.is_empty() {
                        return refused(format!("wait_on entry {n}'s `row` is empty"), shape());
                    }
                    if target == own {
                        return refused(
                            format!("wait_on entry {n} would have \"{own}\" wait on itself"),
                            shape(),
                        );
                    }
                    let board = self.board.snapshot();
                    if !board.iter().any(|r| r.content.trim() == target) {
                        let open: Vec<String> = board
                            .iter()
                            .filter(|r| {
                                !matches!(r.status, TodoStatus::Completed | TodoStatus::Cancelled)
                            })
                            .take(boards::NAMED)
                            .map(|r| format!("\"{}\"", r.content.trim()))
                            .collect();
                        return refused(
                            format!(
                                "wait_on entry {n} names no row: \"{}\" is not on this board{}",
                                target,
                                match open.is_empty() {
                                    true => ", and no open row at all to wait on".to_string(),
                                    false => format!(" — its open rows are {}", open.join(", ")),
                                }
                            ),
                            shape(),
                        );
                    }
                    if row_edges_wait_back(&board, &plan, own, &target) {
                        return refused(
                            format!(
                                "wait_on entry {n} would close a cycle: \"{target}\" already \
                                 waits its own way back to \"{own}\""
                            ),
                            shape(),
                        );
                    }
                    Wait::On(TodoNeed::Row { content: target })
                }
                // The operator, asked - no handle to resolve: the question is the wait, and it
                // ends when they answer it (or when the model takes it off having worked it out).
                "operator" => {
                    let o = obj.get("operator");
                    let question = o
                        .and_then(|o| o.get("question"))
                        .and_then(|q| q.as_str())
                        .unwrap_or("");
                    match operator_need(question, o.and_then(|o| o.get("options"))) {
                        Ok(need) => Wait::On(need),
                        Err(why) => {
                            return refused(
                                format!("wait_on entry {n}'s `operator` is refused: {why}"),
                                OPERATOR_SHAPE.into(),
                            );
                        }
                    }
                }
                // Another SESSION, asked through the room: the one wait this tool cannot check
                // itself, so the ask is made here and the room's refusal is the model's, in the
                // same call. The handle the room resolves is the one the edge records.
                "ask" => {
                    let Some(a) = obj.get("ask").and_then(|a| a.as_object()) else {
                        return refused(
                            format!("wait_on entry {n}'s `ask` is not an object"),
                            ASK_SHAPE.into(),
                        );
                    };
                    if let Some(key) = a
                        .keys()
                        .find(|k| !matches!(k.as_str(), "session" | "room" | "question"))
                    {
                        return refused(
                            format!("wait_on entry {n}'s `ask` has an unknown field `{key}`"),
                            ASK_SHAPE.into(),
                        );
                    }
                    let of = a
                        .get("session")
                        .and_then(|s| s.as_str())
                        .map(str::trim)
                        .unwrap_or("");
                    let question = a
                        .get("question")
                        .and_then(|q| q.as_str())
                        .map(str::trim)
                        .unwrap_or("");
                    if of.is_empty() {
                        return refused(
                            format!("wait_on entry {n}'s `ask` names no `session`"),
                            ASK_SHAPE.into(),
                        );
                    }
                    if question.is_empty() {
                        return refused(
                            format!("wait_on entry {n}'s `ask` has an empty `question`"),
                            ASK_SHAPE.into(),
                        );
                    }
                    let room = a
                        .get("room")
                        .and_then(|r| r.as_str())
                        .map(str::trim)
                        .filter(|r| !r.is_empty());
                    if self.asks.is_none() {
                        return refused(
                            format!("`{of}` cannot be asked anything: this session has no room"),
                            "the todo tool was seated without a room link, so nothing in this \
                             runtime can carry a question to another session. The operator's \
                             answer needs no room — `\"operator\": {…}` asks them."
                                .into(),
                        );
                    }
                    // COLLECTED, not asked: the question is posted by `post_asks` once the board
                    // holds this call, so a row that cannot be written leaves nothing standing in
                    // the room and a row that is written is not left waiting on a question nobody
                    // asked. Nothing about the ask's shape is decided by the room here.
                    pending.push(PendingAsk {
                        content: content.to_string(),
                        of: of.to_string(),
                        room: room.map(str::to_string),
                        question: question.to_string(),
                        because: None,
                        or_external: None,
                    });
                    continue;
                }
                "job" => {
                    let Some(asked) = obj.get("job").and_then(|j| j.as_str()) else {
                        return refused(
                            format!("wait_on entry {n}'s `job` is not a string"),
                            shape(),
                        );
                    };
                    let Some(table) = jobs else {
                        return refused(
                            format!("`{asked}` cannot be waited on: this session runs no jobs"),
                            "this backend has no process host, so there is no job here that could \
                             end."
                                .into(),
                        );
                    };
                    match table.look(asked) {
                        // The full handle goes on the row, whatever the call spelled: it is what
                        // `job_fate` and `RunningJobs` are asked about, and a name is the agent's
                        // word for a job while it is in the table - not a key that survives a restart.
                        Ok(found) if found.running => Wait::On(TodoNeed::Job {
                            handle: found.handle,
                        }),
                        // Already over: nothing to wait for, so no edge, and the rest of the call
                        // is written. The reply names the ending and where its output is.
                        Ok(found) => {
                            ended.push(ended_note(asked, &found.word, &found.handle, content));
                            continue;
                        }
                        Err(JobLookup::Several(_)) => return Err(table.several(asked)),
                        // A background task of the SEAT's own tool, by the shape of its id: nothing
                        // here sees it end, so the seat's word opens it here and `task_done` closes
                        // it. A session's table has no such record, and the refusal names the shapes.
                        Err(JobLookup::Unknown)
                            if seat_task_shaped(asked) && table.open_task(asked) =>
                        {
                            Wait::On(TodoNeed::Job {
                                handle: asked.to_string(),
                            })
                        }
                        Err(JobLookup::Unknown) => {
                            let mut inv = table.unknown(asked);
                            if seat_task_shaped(asked) {
                                inv.payload
                                    .push_str(&format!("\n\n{}", not_a_seats_board(asked)));
                            }
                            return Err(inv);
                        }
                    }
                }
                // A monitor, by the name it was armed under. Nothing here can look a monitor up
                // and nothing needs to: a name that is not watching IS a monitor that has ended, so
                // the edge is the name - the same reading a `needs` monitor already gets.
                "monitor" => match obj.get("monitor").and_then(|m| m.as_str()) {
                    Some(name) if !name.trim().is_empty() => Wait::On(TodoNeed::Monitor {
                        name: name.trim().to_string(),
                    }),
                    Some(_) => {
                        return refused(
                            format!("wait_on entry {n}'s `monitor` names nothing"),
                            "a `monitor` wait names the monitor by the `name` it was armed under \
                             - the one `job_list` and the monitors pane show. An empty name is a \
                             monitor that never existed, so the row would read as free at once."
                                .into(),
                        );
                    }
                    None => {
                        return refused(
                            format!("wait_on entry {n}'s `monitor` is not a string"),
                            shape(),
                        );
                    }
                },
                // A merge-queue row, by the id `queue enqueue` answered. Not checked here, as a
                // `needs` queue edge is not: the sweep frees it when the row lands, and an id that
                // names nothing stays a wait rather than becoming a promise.
                "queue" => match obj.get("queue").and_then(|q| q.as_str()) {
                    Some(id) if !id.trim().is_empty() => Wait::On(TodoNeed::Queue {
                        id: id.trim().to_string(),
                    }),
                    Some(_) => {
                        return refused(
                            format!("wait_on entry {n}'s `queue` names no row"),
                            "a `queue` wait names a merge-queue row by the id `queue` with \
                             `action: \"enqueue\"` answered (`m-…`). An empty id waits for \
                             nothing while saying it waits."
                                .into(),
                        );
                    }
                    None => {
                        return refused(
                            format!("wait_on entry {n}'s `queue` is not a string"),
                            shape(),
                        );
                    }
                },
                // The operator's decision on a page: the short `"<artifact>/<key>"`, or the object
                // `{"artifact": …, "key" | "keys" | "group": …, "doc"?}`. Nothing is read here -
                // the sweep takes the edge off when the verdict is written.
                "decision" => match decision_from_entry(obj.get("decision")) {
                    Ok(need) => Wait::On(need),
                    Err(why) => {
                        return refused(
                            format!("wait_on entry {n}: {why}"),
                            DECISION_SHAPE.to_string(),
                        );
                    }
                },
                "child" => {
                    let Some(asked) = obj.get("child").and_then(|c| c.as_str()) else {
                        return refused(
                            format!("wait_on entry {n}'s `child` is not a string"),
                            shape(),
                        );
                    };
                    let Some(children) = &self.children else {
                        return refused(
                            format!("`{asked}` cannot be waited on: this session has no children"),
                            "this runtime seats `todo_write` without a child resolver, so no \
                             session here was spawned by this one."
                                .into(),
                        );
                    };
                    match children.own_child(asked) {
                        Ok(id) => Wait::On(TodoNeed::Child { id }),
                        Err(why) => {
                            return refused(
                                format!("`{asked}` cannot be waited on: {why}"),
                                shape(),
                            );
                        }
                    }
                }
                // A wait a [`NEED_KINDS`] kind has and no arm above places: reachable only by a
                // kind added to the list without teaching the door, and refused rather than
                // dropped - a wait dropped is a row that starts when the model said it must not.
                other => {
                    return refused(
                        format!("wait_on entry {n}'s `{other}` is a wait this build cannot place"),
                        shape(),
                    );
                }
            };
            plan.push((content.to_string(), wait));
        }
        Ok(Waits {
            plan,
            pending,
            steered,
            room_said,
            ended,
        })
    }
}

/// Whether `to` waits its own way back to `from` along row edges - the `needs` rows the board
/// already holds, and the row waits earlier entries of the same `wait_on` have already planned -
/// so a new "`from` waits on `to`" edge would close a cycle. Depth-first, and row edges only:
/// a cycle through a job, a child or an operator's answer has a way out of itself (they end,
/// and the row is freed), a cycle of ROWS has none - no row of it can ever start.
fn row_edges_wait_back(
    board: &[TodoItem],
    planned: &[(String, Wait)],
    from: &str,
    to: &str,
) -> bool {
    let mut seen: Vec<String> = vec![to.to_string()];
    let mut stack: Vec<String> = vec![to.to_string()];
    while let Some(cur) = stack.pop() {
        let mut nexts: Vec<String> = Vec::new();
        if let Some(row) = board.iter().find(|r| r.content.trim() == cur) {
            for need in &row.needs {
                if let TodoNeed::Row { content } = need {
                    nexts.push(content.trim().to_string());
                }
            }
        }
        for (row, wait) in planned {
            if row.trim() == cur
                && let Wait::On(TodoNeed::Row { content }) = wait
            {
                nexts.push(content.trim().to_string());
            }
        }
        for next in nexts {
            if next == from {
                return true;
            }
            if !seen.contains(&next) {
                seen.push(next.clone());
                stack.push(next);
            }
        }
    }
    false
}

impl TodoWriteTool {
    /// The asks a call carries, posted AFTER the board write - the order this fn exists to state.
    ///
    /// Write first, then ask: an ask posted before a write the board then refuses would stay in
    /// the room with no row to settle or withdraw it. A room that refuses leaves the row written
    /// and the ask not made, and the failure names both halves (`wrote` says whether the board
    /// moved). A crash between the two leaves the questions posted and no row waiting; the reply
    /// names `wait_on` so the model can re-send. Closing that window needs a mark (the
    /// `pending_intent` pattern). The flush is version-gated and whole-board, so readers see one
    /// board.
    #[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
    fn post_asks(
        &self,
        pending: &[PendingAsk],
        wrote: bool,
        room_said: &mut Vec<String>,
    ) -> Result<Moved, Invocation> {
        if pending.is_empty() {
            return Ok(Moved::default());
        }
        let link = self
            .asks
            .as_ref()
            .expect("parse_waits refused an ask without a room");
        // EVERY quote is read before ANY question is posted: a quote that names no row (or two) is
        // refused while nothing has been asked, so the room is never left holding a question for a
        // row that cannot carry the edge, and "the ask was not made" is true of them all.
        for ask in pending {
            if let Err(why) = self.board.wait_lands(&ask.content) {
                return Err(self.ask_failed(ask, wrote, false, &[], &why));
            }
        }
        let mut edges: Vec<(String, Wait)> = Vec::with_capacity(pending.len());
        for ask in pending {
            match link.ask(&ask.of, ask.room.as_deref(), &ask.question) {
                Ok(made) => {
                    if let Some(because) = &ask.because {
                        let mut note = format!(
                            "{because} (ask #{} in `{}`), settled when they answer",
                            made.id, made.room
                        );
                        if let Some(said) = made.note {
                            note.push_str(&format!(". {said}"));
                        }
                        room_said.push(note);
                    } else {
                        room_said.extend(made.note.clone());
                    }
                    edges.push((
                        ask.content.clone(),
                        Wait::On(TodoNeed::Ask {
                            ask: made.id,
                            of: ask.of.clone(),
                            room: made.room,
                            question: ask.question.clone(),
                        }),
                    ));
                }
                // An `external` that named a seat degrades to the words it was given - the wait
                // the model wrote before this change, and one that keeps the row quiet for its
                // window - while a plain `ask` is this call's refusal.
                Err(why) => match &ask.or_external {
                    Some(what) => {
                        room_said.push(format!(
                            "the `external` names `{}`, but the room would not take an ask of it \
                             ({why}), so it stays external",
                            ask.of
                        ));
                        edges.push((
                            ask.content.clone(),
                            Wait::On(TodoNeed::External {
                                what: what.clone(),
                                since_ms: Some(RunningJobs::none().now_ms()),
                            }),
                        ));
                    }
                    None => {
                        // The questions already taken STAY questions, so their edges are written
                        // before the refusal: the sentence that names them is then true, and the
                        // room holds no question this board does not. A write that fails here is
                        // said as well, and then the edges are not claimed.
                        let mut unlanded: Option<String> = None;
                        let kept = match self.board.write(&Changes {
                            waits: &edges,
                            ..Changes::default()
                        }) {
                            Ok(_) => edges.clone(),
                            Err(also) => {
                                // Said in the refusal, not on a list only the success path renders.
                                unlanded = Some(also);
                                Vec::new()
                            }
                        };
                        let mut why = format!("`{}` cannot be asked that: {why}", ask.of);
                        if let Some(also) = unlanded {
                            why.push_str(&format!(
                                "; and the question(s) this call had already taken reached the \
                                 room, but their edges could not be written: {also}"
                            ));
                        }
                        return Err(self.ask_failed(ask, wrote, false, &kept, &why));
                    }
                },
            }
        }
        match self.board.write(&Changes {
            waits: &edges,
            ..Changes::default()
        }) {
            Ok(moved) => Ok(moved),
            // The asks are made and the edges are not: the one arm where the room holds questions
            // this board does not, said rather than left for somebody to find.
            Err(why) => {
                Err(self.ask_failed(&pending[pending.len() - 1], wrote, true, &edges, &why))
            }
        }
    }

    /// The failure a call whose ask did not land is told: ONE sentence naming which half happened,
    /// because "it failed" about a call that wrote its rows is the wrong half of the news. `made` is
    /// the edges this call had already built when it failed - empty unless a question of a
    /// MULTI-ask call was taken before a later one was refused, which is a fact the model must be
    /// told rather than left to discover from a row that waits on a room nobody can see.
    fn ask_failed(
        &self,
        ask: &PendingAsk,
        wrote: bool,
        posted: bool,
        made: &[(String, Wait)],
        why: &str,
    ) -> Invocation {
        let row = ask.content.trim();
        let (reason, payload) = match (posted, wrote) {
            // The order this fn argues for, and the news that goes with it.
            (false, true) => (
                format!(
                    "`{row}` was written and the ask of `{}` was not: {why}",
                    ask.of
                ),
                format!(
                    "Your rows WERE written — the list, the states and every wait that needed \
                     no room — and the ask was not: {why}. `{row}` therefore waits on nothing, \
                     and nothing of the question is standing in the room; send `wait_on` again if \
                     the wait still stands."
                ),
            ),
            // Nothing of THIS call's rows was written - but a multi-ask call may have put its
            // earlier questions on their rows before this one was refused, so "nothing was
            // written" is true only when nothing was taken either.
            (false, false) if made.is_empty() => (
                format!("`{row}` was not written and neither was the ask: {why}"),
                format!("Nothing was written and the ask was not made. {why}"),
            ),
            (false, false) => (
                format!("the ask of `{}` was not made: {why}", ask.of),
                format!("The ask of `{}` was not made: {why}.", ask.of),
            ),
            (true, _) => (
                format!(
                    "the ask of `{}` was made and `{row}` does not carry it: {why}",
                    ask.of
                ),
                format!(
                    "The question WAS posted to the room and the edge is not on the row — {why}. \
                     The room holds a question `{row}` does not record, so the answer will not free \
                     anything: take the wait's question up from the room, or send `wait_on` again \
                     to put the edge on."
                ),
            ),
        };
        let mut payload = payload;
        if !made.is_empty() {
            let rows: Vec<String> = made
                .iter()
                .map(|(c, _)| format!("`{}`", c.trim()))
                .collect();
            // The same list, two truths: with `posted` the questions reached the room and their
            // edges did NOT land (the whole-board write refused them), so the sentence may not
            // claim they stand on rows - it names them as the room's, unbacked here.
            payload.push_str(&format!(
                "\n\n{}",
                if posted {
                    format!(
                        "The question(s) this call DID put to the room, whose edges the board did \
                         NOT take: {}.",
                        rows.join(", ")
                    )
                } else {
                    format!(
                        "The wait(s) this call DID take are on their rows and stand: {}.",
                        rows.join(", ")
                    )
                }
            ));
        }
        if !posted {
            payload.push_str(&format!("\n\n{ASK_SHAPE}"));
        }
        Invocation::failed(reason, payload)
    }

    /// `wait_on` on its own: mark rows already on the board as waiting on a job or a subagent, or
    /// take that off. The handle is checked against what this session actually has - a wait nothing
    /// will ever end would not even keep the row quiet - and anything else is refused by name.
    pub fn wait_on(&self, v: &Value, jobs: Option<&dyn JobTable>) -> Invocation {
        let mut waits = match self.parse_waits(v, jobs) {
            Ok(waits) => waits,
            Err(inv) => return inv,
        };
        // A row this call puts a wait on is LISTED, not counted away as waiting: it is the row the
        // model has to see. The asks' rows are named too - their edges are attached below.
        let mut moved = match self.board.write(&Changes {
            waits: &waits.plan,
            ..Changes::default()
        }) {
            Ok(moved) => moved,
            Err(why) => {
                return Invocation::failed(
                    format!("nothing was marked: {why}"),
                    "quote a row's `content` exactly as the list shows it.".to_string(),
                );
            }
        };
        // And the room last, on the order `post_asks` states: a refused ask leaves the rows this
        // call marked and no question, and the failure says which half happened.
        if !waits.pending.is_empty() {
            let wrote_row = moved.any();
            match self.post_asks(&waits.pending, wrote_row, &mut waits.room_said) {
                Ok(posted) => {
                    moved.waits_mine += posted.waits_mine;
                    moved.waits_theirs += posted.waits_theirs;
                }
                Err(inv) => return inv,
            }
        }
        // The rows this call put a wait on, in the form the write answer lists them - not the
        // whole board, which `todos` is to list.
        let board = self.board.snapshot();
        let mut changed_names: Vec<String> = Vec::new();
        for name in waits
            .plan
            .iter()
            .map(|(c, _)| c.as_str())
            .chain(waits.pending.iter().map(|a| a.content.as_str()))
        {
            let name = name.trim().to_string();
            if !changed_names.contains(&name) && board.iter().any(|t| t.content.trim() == name) {
                changed_names.push(name);
            }
        }
        let changed: Vec<&TodoItem> = board
            .iter()
            .filter(|t| changed_names.iter().any(|c| *c == t.content.trim()))
            .collect();
        let mut out = render_answer(&board, &changed);
        out.push_str(&waits_said(
            &self.board,
            &waits.plan,
            !waits.pending.is_empty(),
            moved.waits_mine,
            moved.waits_theirs,
            &waits.steered,
            &waits.room_said,
        ));
        for note in &waits.ended {
            out.push_str(&format!("{note}\n"));
        }
        Invocation::ok(out)
    }
}

/// What a `wait_on` that landed is told: how many rows moved, and — on the FIRST wait this session
/// attached — the paragraphs a model needs to know what its waits now do. The paragraphs are the
/// tool's manual, not news about this call: they ride one reply and never repeat, while the
/// steered and room sentences are this call's own and always ride. One source of the words,
/// because a call that carries `todos` and `wait_on` together says them in the same reply.
fn waits_said(
    board: &TodoBoard,
    plan: &[(String, Wait)],
    asked: bool,
    mine: usize,
    theirs: usize,
    steered: &[String],
    room_said: &[String],
) -> String {
    let prose = board.take_waits_prose();
    let mut out = format!(
        "\nwaits changed on {mine} of your rows and {theirs} of the operator's (the rest \
         already said that).\n"
    );
    if prose {
        out.push_str(&format!(
            "A row waiting on a running job or a subagent is not asked about \
             until it ends; then it is asked about again. A row waiting on the operator is not \
             asked about until they answer — their heads show the question loudly, the answer \
             reaches you the moment they give it, and the rest of the plan keeps going meanwhile. A \
             row waiting on something OUTSIDE this machine is not asked about for {} from when the \
             wait was attached; then it is asked about again, since nothing here can see that wait \
             end. Its words and status are unchanged. \
             Restating one of YOUR rows in `todos` restates its `needs` too, so a `todos` entry \
             without the wait takes it off.\n",
            human_gap(EXTERNAL_QUIET)
        ));
    }
    for note in steered {
        out.push_str(&format!("{note}\n"));
    }
    // The ask needs its own paragraph: it is the one wait whose edge is also a question in a
    // room, so the model has to know the id and that a restatement keeps it. `asked` is this call's
    // own news - an ask's edge is attached after the write, so it is not on `plan`.
    if asked
        || !room_said.is_empty()
        || plan
            .iter()
            .any(|(_, w)| matches!(w, Wait::On(TodoNeed::Ask { .. })))
    {
        if prose {
            out.push_str(
                "A row waiting on another session's answer is not asked about until it arrives: the \
             question is a row on that session's board and is nagged there, and the room is the \
             one that settles it, so nothing here has to wait on it. Restating the row keeps the \
             ask; `detach` takes it off and withdraws the question from the room.\n",
            );
        }
        for note in room_said {
            out.push_str(&format!("{note}\n"));
        }
    }
    // The wait on another board needs its own line too: the model has to know it will not be
    // asked about that row again, and that the note it gets names the seat and the row.
    if plan
        .iter()
        .any(|(_, w)| matches!(w, Wait::On(TodoNeed::Todo { .. })))
        && prose
    {
        out.push_str(
            "A row waiting on ANOTHER board's row is not asked about until that board finishes \
             it: the sweep reads that board, and when the row is completed — or struck off, or \
             gone from it — you are told which, and woken with it. Nothing here has to wait on \
             it. Restating the row WITHOUT the need takes the wait off, as a job's or a \
             child's goes: `needs` is restated whole.\n",
        );
    }
    // And a wait on one of the seat's own background tasks: only a bridge inside a letibot session
    // sees the task end, so any other seat has to know that its own report releases the row.
    if plan
        .iter()
        .any(|(_, w)| matches!(w, Wait::On(TodoNeed::Job { handle }) if seat_task_shaped(handle)))
        && prose
    {
        out.push_str(
            "A row waiting on one of YOUR OWN background tasks (`b…`, `k…`) is not asked about \
             until the task ends. Inside a letibot session its end is seen and the row is freed; \
             anywhere else you report it with `task_done`: \
             `todo_write {\"task_done\": [\"<the task id>\"]}` takes the wait off that row, and \
             the row is asked about again. `detach` takes it off too.\n",
        );
    }
    out
}

/// The board's resource bounds, in one place: the check every write of a new row passes. It bounds
/// what a call writes and never what a row already is, so an older row can still be restated and
/// moved; the whole list is checked before any of it is written. The row cap counts OPEN rows -
/// pending and in_progress - because completed rows never leave the board, so a cap over every
/// row would wedge a busy session out with no move that clears it.
fn check_rows(
    existing: &[TodoItem],
    rows: &[(String, TodoStatus, Vec<TodoNeed>)],
) -> Result<(), String> {
    let mut fresh_open = 0usize;
    for (content, status, _) in rows {
        if existing.iter().any(|t| t.content.trim() == content.trim()) {
            continue;
        }
        if matches!(status, TodoStatus::Pending | TodoStatus::InProgress) {
            fresh_open += 1;
        }
        let n = content.len();
        if n > TODO_ROW_MAX_BYTES {
            return Err(format!(
                "a row is at most {TODO_ROW_MAX_BYTES} bytes, and that row is {n}"
            ));
        }
    }
    let open = existing
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress))
        .count()
        + fresh_open;
    if open > TODO_ROWS_MAX {
        return Err(format!(
            "a board holds at most {TODO_ROWS_MAX} open rows, and this write would make it \
             {open} open; the cap counts pending and in_progress rows only, so marking finished \
             work `completed` clears a row from the count"
        ));
    }
    Ok(())
}

/// What a write over the board's resource bounds is told, beside the refusal. One spelling,
/// because both writers that can write a new row reach it.
fn rows_why() -> String {
    format!(
        "a row is at most {TODO_ROW_MAX_BYTES} bytes and a board holds at most {TODO_ROWS_MAX} \
         open rows; the cap counts pending and in_progress rows only - completed, cancelled and \
         postponed rows stay on the board but do not count. Shorten the row, or split it into \
         two, and mark finished work `completed` rather than leaving it open."
    )
}

/// One spelling of the score two texts get under the weighting [`RunningJobs::likeliest_wait`]
/// uses: the first document against each of the rest, a cosine over terms weighed by a smoothed
/// idf, `tf · (1 + ln((n+1)/df))` across the `n` documents handed in. The near-duplicate gate
/// ([`NEAR_DUP_FLOOR`]) scores with the same one, over two rows.
fn smoothed_cosines(docs: &[Vec<String>]) -> Vec<f64> {
    let mut df: BTreeMap<&str, f64> = BTreeMap::new();
    for d in docs {
        for t in d.iter().map(String::as_str).collect::<BTreeSet<_>>() {
            *df.entry(t).or_insert(0.0) += 1.0;
        }
    }
    let n = docs.len() as f64;
    let vec = |d: &[String]| -> BTreeMap<String, f64> {
        let mut v: BTreeMap<String, f64> = BTreeMap::new();
        for t in d {
            *v.entry(t.clone()).or_insert(0.0) += 1.0;
        }
        for (t, w) in v.iter_mut() {
            *w *= (1.0 + (n + 1.0) / df.get(t.as_str()).copied().unwrap_or(1.0)).ln();
        }
        v
    };
    let cos = |a: &BTreeMap<String, f64>, b: &BTreeMap<String, f64>| -> f64 {
        let dot: f64 = a.iter().filter_map(|(t, x)| b.get(t).map(|y| x * y)).sum();
        let na = a.values().map(|x| x * x).sum::<f64>().sqrt();
        let nb = b.values().map(|x| x * x).sum::<f64>().sqrt();
        if na == 0.0 || nb == 0.0 {
            0.0
        } else {
            dot / (na * nb)
        }
    };
    let q = vec(&docs[0]);
    docs[1..].iter().map(|d| cos(&q, &vec(d))).collect()
}

/// How alike a new row and an OPEN row have to be before the add is refused: the score is
/// the cosine [`smoothed_cosines`] gives the two rows over their own terms. Set conservatively -
/// a refused row costs one turn, where a second row waiting on the same work stays open for as
/// long as the first. A near-identical rewording (the same task's own words, half or more of them
/// shared, one or two swapped) lands above it; distinct tasks in the same domain land below.
const NEAR_DUP_FLOOR: f64 = 0.70;

/// The near-duplicate gate on rows being ADDED, the board's counterpart of `builtins::notes`: a
/// new row nearly matching an OPEN row is refused and that row named, so a respawned child cannot
/// leave its old row open forever. A row matching only a COMPLETED row is never refused.
fn near_dup_refusal(
    before_all: &[TodoItem],
    rows: &[(String, TodoStatus, Vec<TodoNeed>)],
    renames: &[(String, String)],
) -> Option<Invocation> {
    for (content, status, _) in rows {
        if !matches!(status, TodoStatus::Pending | TodoStatus::InProgress) {
            continue;
        }
        let new = content.trim();
        if before_all.iter().any(|t| t.content.trim() == new) {
            continue; // a restatement of a row already named: a move, not an add
        }
        if renames.iter().any(|(_, to)| to.trim() == new) {
            continue; // the list's new words for a row it left out: an edit, not an add
        }
        let near = before_all
            .iter()
            .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress))
            .map(|t| t.content.trim())
            .find(|old| near_duplicate(old, new));
        let Some(old) = near else { continue };
        return Some(Invocation::failed(
            "this row repeats an open row already on the board".to_string(),
            format!(
                "nothing was written — the board already holds this row. A row that is nearly \
                 a copy of an open one waits on the same work twice, and the copy stays open for as \
                 long as the original:\n\n  \"{old}\"\n\n\
                 Restate the row that exists instead: `update` moves it by quoting its `content` \
                 exactly, and `wait_on` attaches a wait to it in the same call. A genuinely \
                 different task should be worded so it does not read as the same row - or mark the \
                 old one `completed` first, since a row matching only a COMPLETED row is never \
                 refused."
            ),
        ));
    }
    None
}

/// The rewordings in a whole list: a new open row that nearly copies exactly ONE open model row the
/// same list leaves out takes that row's place. A copy of a row the list still names, of an
/// operator row, or of two rows at once stays the gate's to refuse.
fn list_renames(
    before_all: &[TodoItem],
    rows: &[(String, TodoStatus, Vec<TodoNeed>)],
) -> Vec<(String, String)> {
    let named = |text: &str| rows.iter().any(|(c, _, _)| c.trim() == text);
    let mut out: Vec<(String, String)> = Vec::new();
    for (content, status, _) in rows {
        let new = content.trim();
        if !matches!(status, TodoStatus::Pending | TodoStatus::InProgress)
            || before_all.iter().any(|t| t.content.trim() == new)
        {
            continue;
        }
        let near: Vec<&TodoItem> = before_all
            .iter()
            .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress))
            .filter(|t| near_duplicate(t.content.trim(), new))
            .collect();
        let [old] = near.as_slice() else { continue };
        let old_words = old.content.trim();
        if old.by != TodoBy::Model
            || named(old_words)
            || out.iter().any(|(taken, _)| taken.trim() == old_words)
        {
            continue;
        }
        out.push((old.content.clone(), content.clone()));
    }
    out
}

/// Whether a new row `new` is nearly a copy of an open row `old`: one is the other's prefix at a
/// word boundary - the operator's case, the old row verbatim plus a suffix - or the two rows' term
/// cosine is at or above [`NEAR_DUP_FLOOR`].
fn near_duplicate(old: &str, new: &str) -> bool {
    word_prefix(old, new) || word_prefix(new, old) || near_dup_score(old, new) >= NEAR_DUP_FLOOR
}

/// Whether `short` is a prefix of `long`, at a word boundary and at least two words long: "fix"
/// is not a prefix of "fixes the config", but "run the gate" is a prefix of "run the gate, then
/// file the row". The two-word floor keeps a stray one-word lead-in from refusing a different
/// task; a one-word near-copy is what the cosine is for.
fn word_prefix(short: &str, long: &str) -> bool {
    long.len() > short.len()
        && long.starts_with(short)
        && short.split_whitespace().count() >= 2
        && !long[short.len()..].starts_with(|c: char| c.is_alphanumeric())
}

/// The score [`near_duplicate`] compares with [`NEAR_DUP_FLOOR`]: the two rows under the same
/// weighting [`RunningJobs::likeliest_wait`] offers, over the two of them.
fn near_dup_score(old: &str, new: &str) -> f64 {
    smoothed_cosines(&[crate::similarity::terms(new), crate::similarity::terms(old)])
        .first()
        .copied()
        .unwrap_or(0.0)
}

/// A `todos` list as [`parse_rows`] reads it: the rows, and every `wait_on` written INSIDE one of
/// them, normalized to the shape the top-level list takes so both ride one set of rules and one
/// write.
#[derive(Default)]
struct ParsedRows {
    rows: Vec<(String, TodoStatus, Vec<TodoNeed>)>,
    inner: Vec<InnerWait>,
}

/// One `wait_on` written inside its own `todos` entry - the preferred form, because a wait sent
/// as a separate top-level argument is taken away from the row it is for.
struct InnerWait {
    /// The row that carries it, so a refusal can name it.
    row: String,
    /// The entry, with the row's `content` put in: `parse_waits` reads waits by `content`, and an
    /// inner one says its row by being inside it.
    entry: Value,
}

/// One `todos` entry as [`parse_entry`] reads it, with its own `wait_on` already normalized.
struct Entry {
    content: String,
    status: TodoStatus,
    needs: Vec<TodoNeed>,
    waits: Vec<InnerWait>,
}

/// The refusal of ONE entry: what it names, and the sentence that says how to write it. Held apart
/// from [`Invocation`] so a partial write can carry several and name each by its index.
struct Bad {
    reason: String,
    why: String,
}

impl Bad {
    fn of(reason: String, why: &str) -> Self {
        Bad {
            reason,
            why: why.to_string(),
        }
    }
}

/// A refusal read off the [`Invocation`] a nested parser built: the reason and the sentence, which
/// is all a partial write can carry forward from it.
fn as_bad(inv: Invocation) -> Bad {
    let why = inv.payload;
    match inv.outcome {
        letibot_transcript::ToolOutcome::Failed { reason } => Bad { reason, why },
        // The nested parsers only ever answer a refusal; the shape is matched rather than assumed,
        // so a future `Ok` here cannot silently drop a row.
        other => Bad {
            reason: "an entry was refused".to_string(),
            why: format!("{why} ({other:?})"),
        },
    }
}

/// Parse and validate a `todos` list - the shared gate both boards' writes pass. Each row comes
/// back as `(content, status, needs)`, because a plan's order is part of the plan.
///
/// `partial` is `[tools] todo_write_partial`: on, a bad ENTRY is dropped and named in the second
/// half of the answer, and the good ones are written. Off, the first bad one is the caller's
/// refusal, whole, exactly as it always was.
fn parse_rows(list: &[Value], partial: bool) -> Result<(ParsedRows, Vec<Bad>), Bad> {
    let mut rows = Vec::with_capacity(list.len());
    let mut inner = Vec::new();
    let mut dropped = Vec::new();
    for (i, t) in list.iter().enumerate() {
        match parse_entry(t, i) {
            Ok(e) => {
                rows.push((e.content, e.status, e.needs));
                inner.extend(e.waits);
            }
            Err(bad) => {
                if !partial {
                    return Err(bad);
                }
                dropped.push(bad);
            }
        }
    }
    Ok((ParsedRows { rows, inner }, dropped))
}

/// Read the entries a partial write refused, as the sentences the reply carries: the index is in
/// each one's own reason, so what is added is only the count and the way back.
fn dropped_said(dropped: &[Bad]) -> String {
    let list = dropped
        .iter()
        .map(|b| b.reason.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "\n{} of your `todos` entries were refused, and none of them was written: {list}. \
         The rows that landed are above; fix these and send them again.",
        dropped.len()
    )
}

/// One entry of a `todos` list, read whole: an unknown field is refused by name rather than
/// ignored, because ignoring it turns a wrong write into a silent one, and a `wait_on` written
/// inside the entry is normalized here so a wait that cannot be read takes its row with it.
fn parse_entry(t: &Value, i: usize) -> Result<Entry, Bad> {
    let bad = Bad::of;
    if let Some(obj) = t.as_object() {
        for key in obj.keys() {
            if !matches!(key.as_str(), "content" | "status" | "needs" | "wait_on") {
                return Err(if key == "operator" || key == "update" {
                    bad(
                        format!("entry {} has an unknown field `{key}`", i + 1),
                        "`operator` and `update` are TOP-LEVEL arguments, not fields of a \
                         `todos` entry: send one BESIDE `todos`, as {\"todos\": […], \
                         \"update\": [{\"content\": \"<one of YOUR rows, quoted exactly>\", \
                         \"status\": \"completed\"}]}. Left inside an entry it is ignored, \
                         and being ignored is what makes it look like the row changed when \
                         it did not.",
                    )
                } else if key == "target" {
                    // Naming it by name: the generic sentence omits it, and a model that
                    // reads it believes it is gone rather than misplaced.
                    bad(
                        format!("entry {} has an unknown field `{key}`", i + 1),
                        "`target` is a TOP-LEVEL argument, not a field of a `todos` \
                         entry: send it BESIDE `todos`, as {\"target\": \"<the child's \
                         id>\", \"todos\": […]}. It writes your rows onto a CHILD's board, \
                         and one row is written on one board.",
                    )
                } else if key == "by" {
                    bad(
                        format!("entry {} has an unknown field `{key}`", i + 1),
                        "`by` is not yours to send: the author of a row is decided by the \
                         daemon from the session making the call — yours on your own board, \
                         `Parent <your session id>` on a child's. Send only `content` and \
                         `status`.",
                    )
                } else {
                    bad(
                        format!("entry {} has an unknown field `{key}`", i + 1),
                        "a `todos` entry has `content`, `status` and an optional `needs` — an \
                         unknown field is refused rather than ignored.",
                    )
                });
            }
        }
    }
    let Some(content) = t.get("content").and_then(|v| v.as_str()) else {
        return Err(bad(
            format!("entry {} has no content", i + 1),
            "every entry needs `content` (what the step is) and `status`.",
        ));
    };
    if content.trim().is_empty() {
        return Err(bad(
            format!("entry {} is empty", i + 1),
            "an empty entry says nothing; drop it or write the step.",
        ));
    }
    let needs = match t.get("needs") {
        None => Vec::new(),
        Some(v) => {
            let Some(list) = v.as_array() else {
                return Err(bad(
                    format!("entry {} has a `needs` that is not a list", i + 1),
                    "`needs` is a list of the exact `content` of other rows on this list — the \
                     rows this one waits for. Leave it out for a row that waits for nothing.",
                ));
            };
            let mut edges = Vec::with_capacity(list.len());
            for (j, need) in list.iter().enumerate() {
                edges.push(parse_need(need, i, j).map_err(as_bad)?);
            }
            edges
        }
    };
    let status = match t.get("status").and_then(|v| v.as_str()) {
        Some("pending") => TodoStatus::Pending,
        Some("in_progress") => TodoStatus::InProgress,
        Some("completed") => TodoStatus::Completed,
        Some(other) => {
            return Err(bad(
                format!("entry {} has status `{other}`", i + 1),
                "`status` is one of: pending, in_progress, completed.",
            ));
        }
        None => {
            return Err(bad(
                format!("entry {} has no status", i + 1),
                "every entry needs `content` and `status`.",
            ));
        }
    };
    // A `wait_on` INSIDE the entry is the form this tool prefers: the wait belongs to
    // its own row, and a separate top-level argument takes it away from it. Normalized to the
    // shape the top-level list takes, so it rides the same checks and the same one write.
    let mut waits = Vec::new();
    if let Some(given) = t.get("wait_on") {
        waits = normalize_inner_wait(i + 1, content, given)?;
    }
    Ok(Entry {
        content: content.to_string(),
        status,
        needs,
        waits,
    })
}

/// A `wait_on` written inside a `todos` entry, as the entries [`TodoWriteTool::parse_waits`] read:
/// one object or one list of them, each carrying its own row's `content` whether it said so or
/// not. A `content` that says a DIFFERENT row is refused, naming the row: the two spellings of the
/// same fact have to agree, and the entry is the row the wait lands on. `at` is the entry's place
/// in the list, one-based, so a refusal names the entry twice over - by position and by row.
fn normalize_inner_wait(at: usize, row: &str, given: &Value) -> Result<Vec<InnerWait>, Bad> {
    let refused = |what: String| {
        Err(Bad::of(
            what,
            &format!(
                "nothing was written. an entry's `wait_on` is the wait its OWN row carries, \
                 and its `content` is that row: {{\"content\": \"{row}\", \"status\": \"…\", \
                 \"wait_on\": {{\"job\": \"<handle>\"}}}}. One door per wait — two waits are two \
                 entries, each with its own `wait_on`."
            ),
        ))
    };
    let entry = format!("entry {at} \"{row}\"");
    let given: Vec<&Value> = match given {
        Value::Array(list) if !list.is_empty() => list.iter().collect(),
        Value::Object(_) => vec![given],
        other => {
            return refused(format!(
                "{entry} has a `wait_on` that is neither an object nor a list of them, but {other}"
            ));
        }
    };
    let mut out = Vec::with_capacity(given.len());
    for (i, e) in given.iter().enumerate() {
        let sub = match given.len() {
            1 => String::new(),
            n => format!(" entry {} of {n}", i + 1),
        };
        let Some(obj) = e.as_object() else {
            return refused(format!(
                "{entry} has a `wait_on{sub}` that is not an object"
            ));
        };
        if let Some(want) = obj.get("content").and_then(|c| c.as_str())
            && want.trim() != row.trim()
        {
            return refused(format!(
                "{entry} has a `wait_on{sub}` for \"{want}\", which is not its own row"
            ));
        }
        let mut entry = obj.clone();
        entry.insert("content".to_string(), Value::String(row.to_string()));
        out.push(InnerWait {
            row: row.to_string(),
            entry: Value::Object(entry),
        });
    }
    Ok(out)
}

/// Parse a `{content, status}` list - `update` and `operator`, one function. They differ only in
/// which half of the board they aim at, which is the board's business; nothing here can add or
/// remove a row, and an unknown key is refused by name.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn parse_moves(v: Option<&Value>, field: &str) -> Result<Vec<(String, TodoStatus)>, Invocation> {
    let Some(v) = v else {
        return Ok(Vec::new());
    };
    let Some(rows) = v.as_array() else {
        return Err(Invocation::failed(
            format!("`{field}` needs to be a list of `{{content, status}}`"),
            format!(
                "send `{field}` as a list of the rows you are moving, each quoting `content` \
                 exactly as the reply shows it, or leave it out."
            ),
        ));
    };
    let mut out = Vec::with_capacity(rows.len());
    for (i, r) in rows.iter().enumerate() {
        if let Some(obj) = r.as_object() {
            for key in obj.keys() {
                if !matches!(key.as_str(), "content" | "status") {
                    return Err(Invocation::failed(
                        format!("{field} entry {} has an unknown field `{key}`", i + 1),
                        format!(
                            "a `{field}` entry has `content` and `status` — nothing else. The \
                             words are the name and the status is the only thing that moves: a row \
                             is never added or removed by this field."
                        ),
                    ));
                }
            }
        }
        let Some(content) = r.get("content").and_then(|v| v.as_str()) else {
            return Err(Invocation::failed(
                format!("{field} entry {} has no `content`", i + 1),
                "every entry needs `content` — the row's own words, quoted exactly as the list \
                 shows them.",
            ));
        };
        let status = match r.get("status").and_then(|v| v.as_str()) {
            Some("pending") => TodoStatus::Pending,
            Some("in_progress") => TodoStatus::InProgress,
            Some("completed") => TodoStatus::Completed,
            other => {
                return Err(Invocation::failed(
                    format!(
                        "{field} entry {} has status `{}`",
                        i + 1,
                        other.unwrap_or("(none)")
                    ),
                    "`status` is one of: pending, in_progress, completed.",
                ));
            }
        };
        out.push((content.to_string(), status));
    }
    Ok(out)
}

/// Rows named in a reply, for a board too big to repeat: every one while there are few, else the
/// `cap` nearest to `want` (shared words, open rows first), each cut, and how many were not named.
/// A reply that printed every row cost a large board tens of thousands of tokens per call.
fn some_rows<'a>(
    rows: impl Iterator<Item = (String, &'a str, bool)>,
    want: &str,
    cap: usize,
) -> String {
    const CUT: usize = 100;
    let rows: Vec<(String, &str, bool)> = rows.collect();
    let cut = |c: &str| -> String {
        let c = c.trim();
        if c.chars().count() <= CUT {
            c.to_string()
        } else {
            format!("{}…", c.chars().take(CUT).collect::<String>())
        }
    };
    if rows.len() <= cap {
        return rows
            .iter()
            .map(|(label, c, _)| format!("{label}`{}`", cut(c)))
            .collect::<Vec<_>>()
            .join(", ");
    }
    let words: std::collections::HashSet<String> =
        want.split_whitespace().map(|w| w.to_lowercase()).collect();
    let mut ranked: Vec<(usize, bool, usize)> = rows
        .iter()
        .enumerate()
        .map(|(i, (_, c, open))| {
            let shared = c
                .split_whitespace()
                .filter(|w| words.contains(&w.to_lowercase()))
                .count();
            (shared, *open, i)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    let named: Vec<String> = ranked
        .iter()
        .take(cap)
        .map(|&(_, _, i)| format!("{}`{}`", rows[i].0, cut(rows[i].1)))
        .collect();
    format!(
        "{} … and {} more on the board",
        named.join(", "),
        rows.len() - cap
    )
}

/// What a wait asked on a job that had already ended says instead of being written.
fn ended_note(asked: &str, word: &str, handle: &str, content: &str) -> String {
    format!(
        "`{asked}` had already ended ({word}), so `{content}` was not put waiting on it: read \
         what it said with `job_output {handle}` and act on the row."
    )
}

/// A `job` need's name, turned into the handle every reader asks about. A name the table holds
/// becomes that job's handle, a name that fits two jobs is refused, and a name it does not hold is
/// kept only when it is handle-shaped - it may be one this session ran before a restart.
///
/// An ENDED job: an edge the row already carries is kept (a restated plan must not be refused for
/// an ending the sweep has not cleared), while a NEW edge is refused in `wait_on`'s words. One
/// ending is never armed twice.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn resolve_job_needs(
    rows: &mut [(String, TodoStatus, Vec<TodoNeed>)],
    jobs: Option<&dyn JobTable>,
    before: &[TodoItem],
) -> Result<Vec<String>, Invocation> {
    let mut notes = Vec::new();
    let Some(table) = jobs else {
        return Ok(notes);
    };
    for (content, _, needs) in rows.iter_mut() {
        let mut over: Vec<String> = Vec::new();
        // The edges the row already has, which the restatement is keeping.
        let carried: &[TodoNeed] = before
            .iter()
            .find(|t| t.content.trim() == content.trim())
            .map(|t| t.needs.as_slice())
            .unwrap_or_default();
        for need in needs.iter_mut() {
            let TodoNeed::Job { handle } = need else {
                continue;
            };
            match table.look(handle) {
                Ok(found) => {
                    let already = carried
                        .iter()
                        .any(|n| matches!(n, TodoNeed::Job { handle } if handle == &found.handle));
                    // Already over and not an edge the row carries: not written, and said. The rest
                    // of the row and of the call is written.
                    if !found.running && !already {
                        notes.push(ended_note(handle, &found.word, &found.handle, content));
                        over.push(handle.clone());
                        continue;
                    }
                    *handle = found.handle;
                }
                // A handle this table does not hold is kept: it may be one the daemon ran before a
                // restart. A NAME it does not hold is a wait nothing would ever end.
                Err(JobLookup::Unknown) if job_handle_shaped(handle) => {}
                // A background task of the SEAT's own tool, named here for the first time: opened
                // by this row, as `wait_on`'s `job` opens one. A session's table has no such record
                // (`open_task` says so), and the refusal below names the shapes.
                Err(JobLookup::Unknown) if seat_task_shaped(handle) && table.open_task(handle) => {}
                Err(why) => {
                    let refusal = match why {
                        JobLookup::Several(_) => table.several(handle),
                        JobLookup::Unknown => table.unknown(handle),
                    };
                    let mut payload = format!(
                        "a `job` need names a job by the handle `bash` and `job_list` print \
                         (`j…`), or by the name it was started under while it is in this \
                         session's table; the handle is what goes on the row.\n\n{}",
                        refusal.payload
                    );
                    if seat_task_shaped(handle) {
                        payload.push_str(&format!("\n\n{}", not_a_seats_board(handle)));
                    }
                    return Err(Invocation::failed(
                        format!(
                            "nothing was written: the row `{content}` needs a job `{handle}`, \
                             and {}",
                            match why {
                                JobLookup::Several(n) => format!("{n} jobs have that name"),
                                JobLookup::Unknown =>
                                    "no job of this session has that name or handle".to_string(),
                            }
                        ),
                        payload,
                    ));
                }
            }
        }
        needs.retain(|n| !matches!(n, TodoNeed::Job { handle } if over.contains(handle)));
    }
    Ok(notes)
}

/// A child named in `needs` by its slug is stored as its session id, through the door `wait_on`'s
/// `child` goes through. A `job` need that names one of this session's children becomes a `child`
/// need; a session id is never touched.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn resolve_child_needs(
    rows: &mut [(String, TodoStatus, Vec<TodoNeed>)],
    children: Option<&dyn ChildTodos>,
    jobs: Option<&dyn JobTable>,
) -> Result<(), Invocation> {
    // A `job` need that names a job of this session stays a job need, whatever a child is called.
    let a_job = |name: &str| jobs.is_some_and(|t| t.knows(name));
    let Some(children) = children else {
        return Ok(());
    };
    for (content, _, needs) in rows.iter_mut() {
        for need in needs.iter_mut() {
            match need {
                TodoNeed::Child { id } if !id.starts_with("s-") => match children.own_child(id) {
                    Ok(full) => *id = full,
                    Err(why) => {
                        return Err(Invocation::failed(
                            format!(
                                "nothing was written: the row `{content}` needs a child `{id}`"
                            ),
                            format!(
                                "{why}\n\na `child` need names a subagent you started, by the \
                                 handle `task` handed back or by its slug."
                            ),
                        ));
                    }
                },
                TodoNeed::Job { handle } if !job_handle_shaped(handle) && !a_job(handle) => {
                    if let Ok(full) = children.own_child(handle) {
                        *need = TodoNeed::Child { id: full };
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Whether a name is shaped like a handle this daemon mints: a job's `j<digits>`, or a subagent's
/// `s-…` session id (a subagent is backgrounded through the same sink).
fn job_handle_shaped(name: &str) -> bool {
    name.strip_prefix('j')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        || name.starts_with("s-")
}

/// The sentence that refuses a background task id on a board that is not a SEAT's, and says what
/// `job` takes there instead. A daemon's session has no tasks of its own tool, and every job it
/// runs reports its own end, so there is nothing a task-shaped id could be on its board.
fn not_a_seats_board(id: &str) -> String {
    format!(
        "`{id}` has the shape of a background task of a Claude Code SEAT's own tool, which only a \
         seat's board can wait on: this session's jobs end by themselves, and a `job` wait takes a \
         job by its handle (`j…`) or by the name it was started under."
    )
}

/// `task_done`: the background tasks of a SEAT's own tool that ended, by id - a list of task ids
/// and nothing else, and only a seat's table can take it: a daemon's jobs report their own ends.
/// Checked before anything is written and applied after the board's write.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn parse_task_done(v: &Value, jobs: Option<&dyn JobTable>) -> Result<Vec<String>, Invocation> {
    let refused = |what: String| {
        Invocation::failed(
            what,
            format!(
                "nothing was written. `task_done` is a list of the background task ids that \
                 ended, as your own task tools handed them back: {{\"task_done\": \
                 [\"b7c1d2e3a\"]}}. A task id is {TASK_ID_SHAPE}."
            ),
        )
    };
    let Some(list) = v.as_array() else {
        let kind = match v {
            Value::String(_) => "a string",
            Value::Number(_) => "a number",
            Value::Object(_) => "an object",
            Value::Bool(_) => "a boolean",
            Value::Null => "`null`",
            Value::Array(_) => "a list",
        };
        return Err(refused(format!(
            "`task_done` is a list of the background task ids that ended, not {kind}"
        )));
    };
    if list.is_empty() {
        return Err(refused("`task_done` names no task".to_string()));
    }
    let mut ids: Vec<String> = Vec::with_capacity(list.len());
    for (i, v) in list.iter().enumerate() {
        let Some(id) = v.as_str() else {
            return Err(refused(format!(
                "`task_done` entry {} is not a string",
                i + 1
            )));
        };
        if !seat_task_shaped(id) {
            return Err(refused(format!("`{id}` is not a task id: {TASK_ID_SHAPE}")));
        }
        if !ids.iter().any(|have| have == id) {
            ids.push(id.to_string());
        }
    }
    if !jobs.is_some_and(|t| t.holds_seat_tasks()) {
        return Err(Invocation::failed(
            "`task_done` is a Claude Code seat's argument".to_string(),
            "nothing was written. `task_done` reports one of a SEAT's own background tasks \
             (`b…`, `k…`) done, because nothing else can see it end. This session's jobs end by \
             themselves - a row that waits on one is released when the settlement reaches you - so \
             there is nothing to report here."
                .to_string(),
        ));
    }
    Ok(ids)
}

/// One `needs` entry: a plain string (the other row's own words), or the tagged form the store and
/// the wire carry. A kind this build cannot evaluate is refused by name, because a need that
/// cannot be answered must never read as met. Liveness is the daemon's fact, not this one's.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn parse_need(v: &Value, entry: usize, at: usize) -> Result<TodoNeed, Invocation> {
    let where_ = format!("entry {}'s need {}", entry + 1, at + 1);
    let named = |content: &str| -> Result<TodoNeed, Invocation> {
        if content.trim().is_empty() {
            return Err(Invocation::failed(
                format!("{where_} is empty"),
                "a need names another row by its exact `content`; an empty name waits for nothing \
                 while saying it waits.",
            ));
        }
        Ok(TodoNeed::Row {
            content: content.to_string(),
        })
    };
    let child = |id: &str| -> Result<TodoNeed, Invocation> {
        if id.trim().is_empty() {
            return Err(Invocation::failed(
                format!("{where_} names an empty session id"),
                "a `child` need names a subagent by the session id `task` handed back; an empty id \
                 waits for nothing while saying it waits.",
            ));
        }
        Ok(TodoNeed::Child { id: id.to_string() })
    };
    let monitor = |name: &str| -> Result<TodoNeed, Invocation> {
        if name.trim().is_empty() {
            return Err(Invocation::failed(
                format!("{where_} names an empty monitor"),
                "a `monitor` need names a monitor by the `name` it was armed under with `monitor`; \
                 an empty name waits for nothing while saying it waits.",
            ));
        }
        Ok(TodoNeed::Monitor {
            name: name.trim().to_string(),
        })
    };
    let job = |handle: &str| -> Result<TodoNeed, Invocation> {
        if handle.trim().is_empty() {
            return Err(Invocation::failed(
                format!("{where_} names an empty job handle"),
                "a `job` need names a background job by the handle `bash background: true` and \
                 `task` hand back, and the one `job_list` prints; an empty handle waits for nothing \
                 while saying it waits.",
            ));
        }
        Ok(TodoNeed::Job {
            handle: handle.to_string(),
        })
    };
    let external = |what: &str| -> Result<TodoNeed, Invocation> {
        if what.trim().is_empty() {
            return Err(Invocation::failed(
                format!("{where_} names nothing it is waiting for"),
                "an `external` need says WHAT outside this machine the row waits on, in its own \
                 words; an empty `what` waits for nothing while saying it waits.",
            ));
        }
        // Stamped now; a restatement of the same words keeps its first stamp (`keep_answers`).
        Ok(TodoNeed::External {
            what: what.trim().to_string(),
            since_ms: Some(RunningJobs::none().now_ms()),
        })
    };
    match v {
        Value::String(content) => named(content),
        Value::Object(o) => match o.get("kind").and_then(|k| k.as_str()) {
            Some("row") => match o.get("content").and_then(|c| c.as_str()) {
                Some(content) => named(content),
                None => Err(Invocation::failed(
                    format!("{where_} has kind `row` and no `content`"),
                    "a `row` need names the other row with `content` — the exact text this list \
                     shows for it.",
                )),
            },
            Some("child") => match o.get("id").and_then(|c| c.as_str()) {
                Some(id) => child(id),
                None => Err(Invocation::failed(
                    format!("{where_} has kind `child` and no `id`"),
                    "a `child` need names a subagent you started with `task`, by the session id \
                     that call handed back — the full id, as its reply printed it.",
                )),
            },
            Some("job") => match o.get("handle").and_then(|h| h.as_str()) {
                Some(handle) => job(handle),
                None => Err(Invocation::failed(
                    format!("{where_} has kind `job` and no `handle`"),
                    "a `job` need names a background job by its `handle` — the one `bash` with \
                     `background: true` and `job_list` print.",
                )),
            },
            Some("monitor") => match o.get("name").and_then(|n| n.as_str()) {
                Some(name) => monitor(name),
                None => Err(Invocation::failed(
                    format!("{where_} has kind `monitor` and no `name`"),
                    "a `monitor` need names a monitor by the `name` it was armed under with \
                     `monitor` — the one `job_list` and the monitors pane show.",
                )),
            },
            Some("external") => match o.get("what").and_then(|w| w.as_str()) {
                Some(what) => external(what),
                None => Err(Invocation::failed(
                    format!("{where_} has kind `external` and no `what`"),
                    "an `external` need says WHAT is outside this machine, in its own words — a \
                     review on a forge, a deploy, a person's other tool. Nothing here can see its \
                     ending, so the check stays quiet on that row until the row moves.",
                )),
            },
            Some("pid") => match o.get("pid").and_then(|p| p.as_u64()) {
                Some(pid) => pid_need(pid, o.get("start").and_then(|s| s.as_u64()), &where_)
                    .map_err(|(what, why)| Invocation::failed(what, why)),
                None => Err(Invocation::failed(
                    format!("{where_} has kind `pid` and no `pid`"),
                    "a `pid` need names the process to wait on by its number, as \
                     {\"kind\": \"pid\", \"pid\": 1234}. The start time is read from /proc when \
                     the row is written, so a reused pid is not mistaken for this one.",
                )),
            },
            Some("operator") => {
                let question = o.get("question").and_then(|q| q.as_str()).unwrap_or("");
                operator_need(question, o.get("options")).map_err(|why| {
                    Invocation::failed(format!("{where_} is refused: {why}"), OPERATOR_SHAPE)
                })
            }
            // Another BOARD's row - a seat's, another session's - by that board's name and the
            // row's words. Whether a board answers to the name is not this parser's to say: the
            // reader is asked before anything is written.
            Some("todo") => {
                let seat = o.get("seat").and_then(|s| s.as_str()).unwrap_or("");
                let content = o.get("content").and_then(|c| c.as_str()).unwrap_or("");
                other_board(seat, content).map_err(|why| {
                    Invocation::failed(format!("{where_} is refused: {why}"), OTHER_BOARD_SHAPE)
                })
            }
            // A MERGE-QUEUE row, by the id `queue enqueue` answered. Nothing is read here: the
            // sweep frees the edge when the row lands, and an id that names nothing stays a wait
            // rather than becoming a promise.
            Some("queue") => {
                let id = o.get("id").and_then(|i| i.as_str()).unwrap_or("").trim();
                if id.is_empty() {
                    return Err(Invocation::failed(
                        format!("{where_} has kind `queue` and no `id`"),
                        "a `queue` need names a merge-queue row by the id `queue` with `action: \
                         \"enqueue\"` answered (`m-…`); an empty id waits for nothing while saying \
                         it waits.",
                    ));
                }
                Ok(TodoNeed::Queue { id: id.to_string() })
            }
            // The OPERATOR's decision on a PAGE - a vetting document beside an artifact, where the
            // person writes a verdict and words. The address is checked here; the verdict is never
            // read here: that is the sweep's pass, so a key nobody has decided stays a wait.
            Some("decision") => decision_need(
                o.get("artifact"),
                o.get("doc"),
                o.get("key"),
                o.get("keys"),
                o.get("group"),
            )
            .map_err(|why| {
                Invocation::failed(
                    format!("{where_} is refused: {why}"),
                    DECISION_SHAPE.to_string(),
                )
            }),
            // An answer is the OPERATOR's word, never the model's. The kind exists on the board
            // (it is what an answered `operator` edge becomes) and it is refused here by name, so a
            // model cannot write itself an answer and start the row on it.
            Some("answered") => Err(Invocation::failed(
                format!("{where_} has kind `answered`, which only the operator's answer writes"),
                "an `answered` edge is the operator's reply to an `operator` question, put on the \
                 row when they answer it; you cannot write one. A row you restate keeps the answers \
                 it already has, so leave them out.",
            )),
            // And asking another session is a SIDE EFFECT - a question posted in a room - so it
            // cannot ride in on a restatement of the plan. `wait_on` is the one door that asks.
            Some("ask") => Err(Invocation::failed(
                format!(
                    "{where_} has kind `ask`, which only `wait_on` makes: asking is a side effect \
                     in a room, and `todos` is a restatement you may replay"
                ),
                ASK_SHAPE,
            )),
            Some(other) => Err(Invocation::failed(
                format!("{where_} has kind `{other}`, which this build cannot evaluate"),
                "the kinds of need are `row` — another row on this list, by its exact `content` — \
                 `child` — a subagent you started with `task`, by the session id it gave you — and \
                 `job` — a background job, by the handle `job_list` prints — `monitor` — a monitor \
                 you armed, by its name, until it fires or ends — `operator` — a \
                 question for the operator, with at least two `options` — `todo` — a row on ANOTHER \
                 board, a seat's or another session's, by that board's id and the row's words — \
                 `queue` — a merge-queue row, by the id `queue enqueue` answered (`m-…`) — \
                 `decision` — the operator's verdict on a page, by `artifact` and one of `key` / \
                 `keys` / `group` — `pid` — \
                 a process on this host, by its number — and `external` — something outside this \
                 machine, by your own words for it. Send a \
                 row's name as a plain string, or the tagged form {\"kind\": \"row\", \"content\": \
                 \"…\"}, {\"kind\": \"child\", \"id\": \"s-…\"}, {\"kind\": \"job\", \"handle\": \
                 \"j…\"} or {\"kind\": \"todo\", \"seat\": \"lab2x1/cc-…\", \"content\": \"…\"}. A kind \
                 nobody can evaluate is refused rather than dropped: a need that cannot be answered \
                 must never read as met.",
            )),
            None => Err(Invocation::failed(
                format!("{where_} has no `kind`"),
                "a need is either a plain string (the other row's exact `content`) or \
                 {\"kind\": \"row\", \"content\": \"…\"} / {\"kind\": \"child\", \"id\": \"s-…\"} / \
                 {\"kind\": \"job\", \"handle\": \"j…\"}.",
            )),
        },
        _ => Err(Invocation::failed(
            format!("{where_} is neither a string nor an object"),
            "a need is either a plain string (the other row's exact `content`) or \
             {\"kind\": \"row\", \"content\": \"…\"} / {\"kind\": \"child\", \"id\": \"s-…\"} / \
             {\"kind\": \"job\", \"handle\": \"j…\"}.",
        )),
    }
}

/// The `decision` wait from either spelling: the tagged object's fields (`artifact`, and one of
/// `key` / `keys` / `group`, with `doc` optional), or the short `"<artifact>/<key>"` a `wait_on`
/// entry's `decision` takes. Nothing is asked of the server here: an address that cannot be reached
/// is a wait that stands, not a refusal - a model is never told to write the verdict.
fn decision_need(
    artifact: Option<&Value>,
    doc: Option<&Value>,
    key: Option<&Value>,
    keys: Option<&Value>,
    group: Option<&Value>,
) -> Result<TodoNeed, String> {
    let text = |v: Option<&Value>| -> String {
        v.and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
    };
    let artifact = text(artifact);
    if artifact.is_empty() {
        return Err("a `decision` wait names no `artifact`".to_string());
    }
    if keys.is_some() && keys.and_then(|v| v.as_array()).is_none() {
        return Err(format!("`{artifact}`'s `keys` is not a list of keys"));
    }
    let keys: Vec<String> = keys
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|k| k.as_str())
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let key = text(key);
    let group = text(group);
    if key.is_empty() && keys.is_empty() && group.is_empty() {
        return Err(format!(
            "`{artifact}` is a page of verdicts: say which one the row waits on with `key`, a set \
             of them with `keys`, or a whole group with `group`"
        ));
    }
    Ok(TodoNeed::Decision {
        artifact,
        doc: text(doc),
        key,
        keys,
        group,
        progress: None,
    })
}

/// The `decision` value of a `wait_on` entry: either spelling - the short
/// `"<artifact>/<key>"` or the object form - into the need.
fn decision_from_entry(v: Option<&Value>) -> Result<TodoNeed, String> {
    match v {
        Some(Value::String(short)) => {
            let (artifact, key) = short.split_once('/').unwrap_or((short.as_str(), ""));
            decision_need(
                Some(&Value::String(artifact.trim().to_string())),
                None,
                Some(&Value::String(key.trim().to_string())),
                None,
                None,
            )
        }
        Some(Value::Object(o)) => decision_need(
            o.get("artifact"),
            o.get("doc"),
            o.get("key"),
            o.get("keys"),
            o.get("group"),
        ),
        Some(_) | None => Err(
            "a `decision` wait is \"<artifact>/<key>\" or {\"artifact\": \"…\", \"key\": \"…\"}"
                .to_string(),
        ),
    }
}

/// The shape of a `decision` wait, for every refusal that shapes one.
const DECISION_SHAPE: &str = "a `decision` wait is {\"artifact\": \"<the artifact the page is \
published under>\" and ONE of \"key\": \"<one key of it>\" / \"keys\": [\"…\"] / \"group\": \"<a \
group of them>\"}, with \"doc\" optional (artifactd's `decisions` when left out); a `wait_on` entry \
also takes the short form \"decision\": \"<artifact>/<key>\". The row is released when EVERY key \
named holds the operator's verdict, and a refusal on any of them is said on the row as soon as it \
lands.";

/// A pid edge, made exact: the process's start time, read here and now unless the call named
/// one. Refused - with the reason - for a pid nothing is running under, because a wait settled by
/// an exit is a wait on nothing.
fn pid_need(pid: u64, start: Option<u64>, where_: &str) -> Result<TodoNeed, (String, String)> {
    if pid == 0 {
        return Err((
            format!("{where_} names pid 0"),
            "a `pid` wait names the process to wait on by its number - the one `ps` prints.".into(),
        ));
    }
    // Given a start time, it is taken as given: `wait_on` may be repeated by a caller that kept
    // the pair, and a process this host can no longer see is the ending that pair describes.
    if let Some(start) = start.filter(|s| *s > 0) {
        return Ok(TodoNeed::Pid {
            pid: pid as u32,
            start,
        });
    }
    match crate::exec::procs::read(pid as u32) {
        Some(info) => Ok(TodoNeed::Pid {
            pid: pid as u32,
            start: info.start,
        }),
        None => Err((
            format!("{where_} names pid {pid}, and this host is not running it"),
            "a pid wait ends when that process EXITS, so a number nothing is running under has \
             nothing to wait for. Start it first, or name a job (`wait_on`'s `job`) if this runtime \
             started it."
                .into(),
        )),
    }
}

/// What a `todo` wait looks like, for the sentence a refusal ends with. The same shape in `needs`
/// and in `wait_on`, because a wait on another board is no side effect - it is an edge.
const OTHER_BOARD_SHAPE: &str = "a `todo` wait is {\"kind\": \"todo\", \"seat\": \
     \"lab2x1/cc-<session>\", \"content\": \"<that row's exact words>\"} — or, through `wait_on`, \
     {\"content\": \"<your row>\", \"todo\": {\"seat\": \"lab2x1/cc-…\", \"content\": \
     \"…\"}}. The seat is an ID (`<host>/<local>`, what its own `todos` call answers with) or \
     another session of this project by its id; a name is refused with the id it means. A board \
     of another project is refused, and `external` is the wait for what nothing here can watch.";

/// A `todo` edge, checked for shape alone: a seat named and a row named. Whether that board answers
/// is the reader's question, asked before anything is written.
fn other_board(seat: &str, content: &str) -> Result<TodoNeed, String> {
    let seat = seat.trim();
    let content = content.trim();
    if seat.is_empty() {
        return Err(
            "it names no `seat` — say WHOSE board the row is on: a seat's ID (`lab2x1/cc-…`, \
             what its own `todos` call answers with) or another session of this project by its id"
                .into(),
        );
    }
    if content.is_empty() {
        return Err(
            "it names no `content` — the row's exact words, as that board shows them".into(),
        );
    }
    Ok(TodoNeed::Todo {
        seat: seat.to_string(),
        content: content.to_string(),
    })
}

/// A `todo` need checked against the board it names, before anything is written: the board is read
/// once per name, and a name or a row this project has not got is refused rather than stored as an
/// edge nothing would ever free.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn resolve_seat_needs(
    rows: &mut [(String, TodoStatus, Vec<TodoNeed>)],
    boards: Option<&dyn Boards>,
) -> Result<(), Invocation> {
    let mut read: BTreeMap<String, Result<Board, String>> = BTreeMap::new();
    for (content, _, needs) in rows.iter_mut() {
        for need in needs.iter_mut() {
            let TodoNeed::Todo {
                seat,
                content: want,
            } = need
            else {
                continue;
            };
            let Some(boards) = boards else {
                return Err(Invocation::failed(
                    format!(
                        "nothing was written: the row `{content}` waits on `{seat}`'s \"{want}\", \
                         and this runtime holds no store to read another board from"
                    ),
                    OTHER_BOARD_SHAPE,
                ));
            };
            let board = read
                .entry(seat.clone())
                .or_insert_with(|| boards.board_of(seat));
            let why = match board {
                Ok(Board::Rows(rows)) => match check_wait(rows, want) {
                    Ok(()) => continue,
                    Err(why) => why,
                },
                Ok(Board::Unknown(why)) => why.clone(),
                Err(why) => why.clone(),
            };
            return Err(Invocation::failed(
                format!("nothing was written: the row `{content}` cannot wait on `{seat}` — {why}"),
                OTHER_BOARD_SHAPE,
            ));
        }
    }
    Ok(())
}

/// What an `operator` wait looks like, for the sentence a refusal ends with.
const OPERATOR_SHAPE: &str = "an `operator` wait is {\"question\": \"<one question for the \
     operator>\", \"options\": [\"<choice>\", \"<choice>\", …]} — as a need on one of your \
     rows, {\"kind\": \"operator\", \"question\": …, \"options\": […]}; through `wait_on`, \
     {\"content\": \"<the row>\", \"operator\": {\"question\": …, \"options\": […]}}. At least \
     two options, each a short distinct choice: the operator is given them as a list to pick from, \
     and can always add a note, type their own answer or abstain besides.";

/// What an `ask` wait looks like, for the sentence a refusal ends with. `wait_on` only: asking is
/// a side effect in a room, and `needs` is a restatement somebody could replay.
const ASK_SHAPE: &str = "an `ask` wait is {\"content\": \"<the row>\", \"ask\": {\"session\": \
     \"<another session's handle>\", \"room\": \"<a room, optional>\", \"question\": \"<one \
     question>\"}} — through `wait_on` only, because asking is a side effect and `todos`' `needs` \
     cannot spell it. The session must be a top-level session on this host; `room` defaults to the \
     room `say` would post in.";

/// An `operator` wait, checked: the one validation `todos`' `needs` and `wait_on` share. The
/// question must say something and there must be a real choice - at least two options, none empty
/// and no two the same. Free text and an abstention are the card's.
fn operator_need(question: &str, options: Option<&Value>) -> Result<TodoNeed, String> {
    let question = question.trim();
    if question.is_empty() {
        return Err("the question is empty — say what you need the operator to decide".into());
    }
    let Some(list) = options.and_then(|o| o.as_array()) else {
        return Err(
            "it has no `options` list — the operator is given a choice, so offer one".into(),
        );
    };
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for (i, o) in list.iter().enumerate() {
        let Some(text) = o.as_str().map(str::trim) else {
            return Err(format!("option {} is not a string", i + 1));
        };
        if text.is_empty() {
            return Err(format!("option {} is empty", i + 1));
        }
        if out.iter().any(|seen| seen == text) {
            return Err(format!("option {} repeats `{text}`", i + 1));
        }
        out.push(text.to_string());
    }
    if out.len() < 2 {
        return Err(format!(
            "it offers {} option{} — the operator must be given a CHOICE, so offer at least two \
             (they can always type their own answer besides)",
            out.len(),
            if out.len() == 1 { "" } else { "s" }
        ));
    }
    Ok(TodoNeed::Operator {
        question: question.to_string(),
        options: out,
    })
}

/// The board as the model reads it, for a reader outside this tool: the same text a `todo_write`
/// answers with, so a cleared conversation starts in the words, marks and authors the model will
/// meet in its next answer.
pub fn board_text(todos: &[TodoItem]) -> String {
    render(todos)
}

/// The list, the way the model wrote it.
fn render(todos: &[TodoItem]) -> String {
    render_rows(todos, |_| true)
}

/// A row that waits on something live: the check asks about it when the wait ends, so it is not
/// work for now.
fn waits(t: &TodoItem) -> bool {
    t.needs.iter().any(|need| {
        !matches!(
            need,
            TodoNeed::Answered { .. }
                | TodoNeed::Room { working: false, .. }
                // An ask one is owed is met: it is the ASKER's row that waits, and saying this
                // board is waiting would silence the very row that has to be worked on.
                | TodoNeed::Owed { .. }
        )
    })
}

/// What a `todo_write` answers with: the rows THIS call changed, drawn as the list draws
/// them, then one count line over the whole board. The old answer read every open row back, which
/// cost a long plan a thousand bytes per update; the board itself is `todos`' to list.
fn render_answer(todos: &[TodoItem], changed: &[&TodoItem]) -> String {
    let mut out = String::new();
    for (i, t) in changed.iter().enumerate() {
        out.push_str(&row_line(t, i + 1));
    }
    out.push_str(&count_line(todos));
    out
}

/// The board whole, as `todo_read` answers it: every row in the words, marks and authors
/// `todo_write` draws, then the same count line its own answer ends with.
fn render_reading(todos: &[TodoItem]) -> String {
    let mut out = if todos.is_empty() {
        "the todo list is empty — nothing is on this board\n".to_string()
    } else {
        let rows: Vec<&TodoItem> = todos.iter().collect();
        let mut out = format!("the todo list as it stands ({} rows):\n", rows.len());
        for (i, t) in rows.iter().enumerate() {
            out.push_str(&row_line(t, i + 1));
        }
        out.push_str(&legends(&rows));
        out
    };
    out.push_str(&count_line(todos));
    out
}

/// The count line both answers end with: the open rows (of which the ones being worked on), the
/// ones waiting on something, and the finished ones. Not a list - a long plan's list is
/// `todo_read`'s to draw.
fn count_line(todos: &[TodoItem]) -> String {
    let open = todos
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress) && !waits(t))
        .count();
    let waiting = todos
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Pending | TodoStatus::InProgress) && waits(t))
        .count();
    let done = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count();
    let mut out = format!("{open} open, {waiting} waiting, {done} done");
    // `open` counts the rows being worked on too; the number on its own does not say how many of
    // them have been started, which is the one thing a reader wants to know first.
    let working = todos
        .iter()
        .filter(|t| t.status == TodoStatus::InProgress && !waits(t))
        .count();
    if working > 0 {
        out.push_str(&format!(", {working} in progress"));
    }
    // Rows the operator set aside or struck off are not work, and counting them apart keeps the
    // count line honest about what the board holds.
    let aside = todos
        .iter()
        .filter(|t| matches!(t.status, TodoStatus::Postponed | TodoStatus::Cancelled))
        .count();
    if aside > 0 {
        out.push_str(&format!(" ({aside} set aside or struck off)"));
    }
    out.push('\n');
    out
}

/// One row of the list, as both the read and the write answer draw it: number, mark, the row's own
/// words, its author, and what it waits for.
fn row_line(t: &TodoItem, n: usize) -> String {
    let mark = match t.status {
        TodoStatus::Pending => "[ ]",
        TodoStatus::InProgress => "[~]",
        TodoStatus::Completed => "[x]",
        // The operator's own marks. See the legend below the list for what each means to the
        // reader that has to act on it.
        TodoStatus::Postponed => "[p]",
        TodoStatus::Cancelled => "[c]",
    };
    // And who wrote it, or `operator` is a field the model cannot aim: a row marked with the
    // operator's name moves with `operator`, one marked yours with `update`, and a parent's with
    // no field at all. Content is printed verbatim - it is the name to quote back.
    let author = match &t.by {
        TodoBy::Operator => "the operator's".to_string(),
        // The operator's own string, verbatim and in full - `Parent s-…` - because a
        // child reading its own board has to be able to tell what it decided from what it
        // was told, and by whom.
        TodoBy::Parent(who) => who.clone(),
        // The queue's own word. A row of the merge queue's is one no field of this tool
        // disposes of: the verdict takes it off, and the daemon replaces the half from the store.
        TodoBy::Queue => "the merge queue's".to_string(),
        TodoBy::Model => "yours".to_string(),
        TodoBy::Peer(handle) => format!("{handle}'s (driving this session)"),
    };
    format!(
        "  {n}. {mark} {content}  — {author}{waits_and_answered}",
        content = t.content,
        waits_and_answered = {
            // And what it waits for: an edge the model cannot see is an edge it cannot maintain, so
            // the first rewrite of a row's text would silently break every edge into it.
            let named: Vec<String> = t
                .needs
                .iter()
                // A room edge with nothing coming is not a wait, and the line says `waiting on`:
                // listing it would tell the model to wait for what it must finish. An `owed`
                // edge is the same, one door over: it is met, and the asker's row waits.
                .filter(|need| {
                    !matches!(
                        need,
                        TodoNeed::Answered { .. }
                            | TodoNeed::Room { working: false, .. }
                            | TodoNeed::Owed { .. }
                    )
                })
                .map(|need| match need {
                    TodoNeed::Row { content } => format!("`{}`", content.trim()),
                    // The child, by its id, because that is what the model has to hand to
                    // `task_result` - the same rule the nag's own line keeps.
                    TodoNeed::Child { id } => format!("the child `{id}`"),
                    // The job, by its handle, because that is what the model has to hand
                    // `job_output` or `job_kill` - the same rule the child's id keeps, and the
                    // same rule the nag's own line keeps.
                    TodoNeed::Job { handle } => format!("the job `{handle}`"),
                    TodoNeed::Monitor { name } => format!("the monitor `{name}`"),
                    TodoNeed::Pid { pid, .. } => format!("the process `{pid}`"),
                    // The room's item, by the number `room`'s own verbs take - the edge
                    // the daemon's room pass puts on a `you hold …` row while the room is
                    // working on it, so a model reading its list sees why the row is quiet.
                    TodoNeed::Room { item, .. } => format!("the room item `#{item}`"),
                    // The operator, by the question - the words they were asked, so the
                    // model can see what it is waiting for and try to work it out itself.
                    TodoNeed::Operator { question, .. } => {
                        format!("the OPERATOR — asked \"{}\"", question.trim())
                    }
                    // The peer, by its handle and its words - *"`serenedb` - asked \"which
                    // port?\" (ask #4211 in host)"* - so the model reads who holds it and
                    // which ask the room will settle.
                    TodoNeed::Ask {
                        ask,
                        of,
                        room,
                        question,
                    } => format!(
                        "the session `{}` - asked \"{}\" (ask #{ask} in {room})",
                        of.trim(),
                        question.trim()
                    ),
                    TodoNeed::Owed { .. } => unreachable!("filtered above"),
                    TodoNeed::Answered { .. } => unreachable!("filtered above"),
                    // In the reader's own words: they are all the edge has, and they say what
                    // the row is waiting for better than any word this build could add.
                    TodoNeed::External { what, .. } => what.trim().to_string(),
                    // Another board's row, by that board's name and the row's own words: the
                    // reader sees whose work it is, and the sweep frees it when they finish.
                    TodoNeed::Todo { seat, content } => {
                        format!("{}'s \"{}\"", seat.trim(), content.trim())
                    }
                    // A merge-queue row, by the id `queue` prints: the reader sees which
                    // branch its row waits on, and the sweep closes the row when it lands.
                    TodoNeed::Queue { id } => format!("the queue row `{id}`"),
                    // The operator's verdict on a page, with how far the vetting has got: the row
                    // reads whose decision it is and what is still open, not only that it waits.
                    TodoNeed::Decision {
                        artifact, progress, ..
                    } => {
                        let label = decisions::Want::from_need(need)
                            .map(|(a, d, w)| w.label(&a, &d))
                            .unwrap_or_else(|| format!("{artifact}, which key is not said"));
                        match progress.as_deref() {
                            Some(line) if !line.is_empty() => format!("{label} — {line}"),
                            _ => format!("{label} (the operator's verdict, on the page)"),
                        }
                    }
                    TodoNeed::Placement { id, .. } => {
                        format!("the placement hold `{id}`, a start waiting for a seat")
                    }
                    TodoNeed::Unknown => "a kind this build cannot evaluate".to_string(),
                })
                .collect();
            // And what the operator ANSWERED, on the row it unblocked: *"todo becomes
            // unblocked with reply attached"*. Said after the waits, so a row that was asked
            // twice reads in order.
            let answered: Vec<String> = t
                .needs
                .iter()
                .filter_map(|need| match need {
                    TodoNeed::Answered {
                        question, reply, ..
                    } => Some(format!(
                        "  (answered: you asked \"{}\" — {})",
                        question.trim(),
                        reply
                    )),
                    _ => None,
                })
                .collect();
            let waiting = if named.is_empty() {
                String::new()
            } else {
                format!("  (waiting on {})", named.join(", "))
            };
            format!("{waiting}{}\n", answered.join(""))
        }
    )
}

/// The rows `keep` admits, numbered as shown; the header counts the whole board.
fn render_rows(todos: &[TodoItem], keep: impl Fn(&TodoItem) -> bool) -> String {
    if todos.is_empty() {
        return "the todo list is now empty".into();
    }
    let shown: Vec<&TodoItem> = todos.iter().filter(|t| keep(t)).collect();
    let mut out = if shown.len() == todos.len() {
        format!("the todo list is now ({}):\n", todos.len())
    } else {
        format!(
            "the todo list is now ({} rows, {} open shown):\n",
            todos.len(),
            shown.len()
        )
    };
    let todos = shown;
    for (i, t) in todos.iter().enumerate() {
        out.push_str(&row_line(t, i + 1));
    }
    out.push_str(&legends(&todos));
    out
}

/// What the operator's two marks mean, said only when a row carries one: a mark with no legend
/// reads as the model's to pick up, and both of these are rows it must not propose again.
fn legends(rows: &[&TodoItem]) -> String {
    let mut out = String::new();
    if rows.iter().any(|t| t.status == TodoStatus::Postponed) {
        out.push_str(
            "\n`[p]` is a row the OPERATOR has set aside — it is still on the board, it is not work \
             you are being asked for, and your own `todo_write` does not lift it: do not propose it \
             again. They lift it themselves when they want it back.\n",
        );
    }
    // And what `[c]` means, one word over: a row the operator struck off stays in the history and
    // is not work, so it must not be proposed, restored or re-worded.
    if rows.iter().any(|t| t.status == TodoStatus::Cancelled) {
        out.push_str(
            "\n`[c]` is a row the OPERATOR has STRUCK OFF — it stays in the history and it is not \
             work you are owed: do not propose it, do not restore it, and do not put it back on the \
             list under other words.\n",
        );
    }
    out
}

#[cfg(test)]
mod tests;
