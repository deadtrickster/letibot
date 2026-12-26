//! Subagents: the runner behind `task`, the child session's own turn loop,
//! and the bookkeeping (slots, records, spawn parameters) around it. The parent
//! half of every door stays on `Harness`; the child half is `serve_child_with`.
use super::*;
use letibot_tokencore::store::{IntentKind, Join, NewIntent};
// `Placement` names where a child's tools run, and both the spawn and the config it builds read it.
// `StopBy` is WHO stands at a stop door, kept in the child's row so a resume can tell the doors apart.
use letibot_tools::builtins::task::{Placement, StopBy};
// What a `brief_worktree` layer may drop from a child's seat: a union of denials, and nothing else.
use letibot_tools::schema::Downgrade;

impl Harness {
    /// Stop this session's children, and say so on its own log: the downward edge, for a caller that
    /// holds a `Harness` rather than a `HubSteering`. All the stop doors go through
    /// `stop_children_first`, which is the one implementation. `by` is WHO is stopping them, and each
    /// child's row keeps the word: the daemon closing the session a child runs under is not a person
    /// stopping that child, and only the second is final when a resume is asked for.
    pub fn stop_children(&self, by: StopBy) -> Option<String> {
        stop_children_first(Some(&self.subagents), &self.hub, by)
    }

    /// Why this session may NOT be parked right now, or `None` when it may: a child of this session
    /// that still has a thread, a job still running in its process host, and its unsettled children.
    /// Each is a fact that dropping the harness would lose or orphan, and each is asked of its owner.
    pub fn unsettled_children(&self) -> usize {
        self.subagents.unsettled_children()
    }

    /// Whether this session is a child that nothing is running - abandoned, ended, or left `running`
    /// by a daemon that has since stopped. See [`crate::subagent_record::idle_child`], which holds
    /// the fact and the reason it is read off the store rather than off this hub.
    ///
    /// It is the two doors that would otherwise spend a turn on a session with nobody to carry it on:
    /// the reseat card at this session's open (`Harness::announce_the_open`), and the reseat's own
    /// turn telling the model to carry on - which for a child means doing its `[parent]` brief again.
    /// `false` when there is no row to read, where nothing here has changed.
    pub(crate) fn idle_child(&self) -> bool {
        self.cfg.is_child()
            && self
                .store
                .as_ref()
                .and_then(|store| {
                    crate::subagent_record::idle_child(
                        store,
                        &self.cfg.session_id,
                        letibot_sessionlog::registry::now_ms(),
                    )
                })
                .unwrap_or(false)
    }

    pub fn park_refusal(&self) -> Option<&'static str> {
        // A limit clock is one more such fact: the turn it owes is taken up by the thread that holds
        // the harness (`serve_child_with`), and a child parked as store-only has none until something
        // reopens it.
        if self.limit_due_at().is_some() {
            return Some(
                "it is waiting on a usage limit, and the turn it owes goes on by itself at the reset",
            );
        }
        if self.subagents.live_children() > 0 {
            return Some("a subagent it started is still alive");
        }
        if self.live_jobs() > 0 {
            return Some("a job it started is still running");
        }
        None
    }

    /// The background jobs this session started that are still running, as its own process host
    /// lists them: whether this session may be parked, and whether a VM child's turn may end.
    /// Not `running_jobs`, which is the plan-check's question about a board's rows.
    pub fn live_jobs(&self) -> usize {
        self.open_jobs().len()
    }

    /// Wait until every subagent in this tree has left its own thread, up to `timeout`; `true` when they
    /// all have. Call it after the hubs are closed, which is what makes it finite. It sends and stops
    /// nothing itself, so on a live tree with a child mid-turn it waits for that turn.
    pub fn wait_for_children(&self, timeout: std::time::Duration) -> bool {
        self.subagents.wait_for_children(timeout)
    }
}

/// A session's default name from its first message: the first five words of the first line, as a
/// slug (`fix-the-parser-bug`). Deterministic and no model call, because a name is an ADDRESS a person
/// types a week later. Empty for a message with no words, and the caller then leaves it unnamed.
pub fn derive_title(text: &str) -> String {
    const WORDS: usize = 5;
    const MAX: usize = 48;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let words: Vec<&str> = line
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .take(WORDS)
        .collect();
    let mut out = letibot_tokencore::store::slug_of(&words.join(" "));
    if out.chars().count() > MAX {
        out = out.chars().take(MAX).collect();
        while out.ends_with('-') {
            out.pop();
        }
    }
    out
}

/// How long a subagent's title may be: a display bound, not an address bound. The head trims the row to
/// the width it actually has, so the only job left for this number is stopping something pathological.
pub const SUBAGENT_TITLE_MAX: usize = 256;

/// The subtask, as the subagent's title. Not `derive_title`, and the difference is a defect: that bound is
/// the fabric address, while a title is a row in the pane whose only cap is the terminal's width. The head
/// trims; a child spawned without a name takes its worktree branch's slug, else the prompt's derivation.
pub(crate) fn legacy_slug(spec: &letibot_tools::builtins::task::TaskSpec, prompt: &str) -> String {
    spec.worktree
        .as_ref()
        .filter(|w| !w.main_tree)
        .and_then(|w| w.branch.strip_prefix("agent/"))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| letibot_tools::builtins::task::slug_from_prompt(prompt))
}

pub(crate) fn subagent_title(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let mut out = line.to_string();
    if out.chars().count() > SUBAGENT_TITLE_MAX {
        out = out.chars().take(SUBAGENT_TITLE_MAX - 1).collect::<String>();
        out.push('…');
    }
    out
}

/// The visible text of a batch of appended items.
pub(crate) fn visible_text(items: &[TranscriptItem]) -> String {
    let mut out = String::new();
    for i in items {
        if let TranscriptItem::Assistant { text, .. } = i {
            out.push_str(text);
        }
    }
    out
}

/// The real `task` runner: spawns a persistent subagent session and runs it to completion, returning its
/// answer. A subagent is a full session with its own hub, store row and harness, governed by the parent's
/// ruleset, whose ask is posted to the tree's ROOT. A slot is one child as the parent sees it.
pub(crate) struct TaskSlot {
    pub(crate) state: std::sync::Mutex<letibot_tools::builtins::task::TaskStatus>,
    settled: std::sync::Condvar,
    /// Whether this subagent was stopped rather than finishing, which is the one thing its result cannot
    /// say: an interrupted turn still returns text, so a `Done` read as an answer would hand the parent a
    /// truncated reply under the child's name. Set by `kill` before the interrupt is sent.
    killed: std::sync::atomic::AtomicBool,
    /// WHO stopped this child, once a stop has been marked on it: the WORD its row keeps in
    /// `subagent_run.stopped_by`, not a code of our own. The kill flag alone cannot say it, and a
    /// settlement that arrives AFTER the interrupt (a `Done` off an aborted stream, a `Killed` the
    /// turn ends on) has to write the same word the interrupt wrote, which is why it rides the slot
    /// and not only the row. It is a word and not a byte because an ancestor's cause carries that
    /// session's handle (`ancestor:<handle>`), and a reader of the row and a reader of the slot must
    /// not need two tables to say the same thing. No cause marked reads as the child's own turn
    /// ending over a killed job - nobody's act.
    stop_cause: std::sync::Mutex<Option<Box<str>>>,
    /// Which session started this child: the one field supervision needs, because the tree's handle list
    /// is shared and only the owning runner may stop a child. `task_result` reads the whole list on
    /// purpose, so any ancestor can collect; stopping is the other direction and goes to the parent.
    owner: String,
    /// Whether the child's own thread has ended. Not the same question as its state: a child that has
    /// ANSWERED is still alive and still owns whatever it started, so it must still be stopped. This is
    /// what makes `stop_all` skip a child that is really gone rather than interrupt nothing.
    exited: std::sync::atomic::AtomicBool,
    /// Whether the thread ended by PARKING: a parked child's thread has exited like any other and is not
    /// gone, because its session is in the store. `send` reopens it rather than refusing a message to a
    /// thread that has ended.
    parked: std::sync::atomic::AtomicBool,
    /// The child's row in the store, moved when this slot settles or is stopped: what a later daemon reads
    /// to bring the child back. `None` for a slot with no store behind it.
    record: Option<crate::subagent_record::SubagentRecord>,
    /// The child's name: what a handle may be given as, and what every sentence about the child labels it
    /// by. `None` for a slot made without a spec, whose name is in its record.
    slug: Option<String>,
    /// The newest answer of the child's turns AFTER the one this slot settled: `task_result` reads
    /// it, since the first answer is no longer the child's last word.
    again: std::sync::Mutex<Option<String>>,
    /// Whether the child's record kept that later answer. It is what decides whether a reader being
    /// handed the text lets the slot drop its copy: where no row landed, the slot's is the only one.
    again_durable: std::sync::atomic::AtomicBool,
    /// The wait a `Running` state can be: the child's turn ended over jobs it still holds, so it has
    /// not answered. `Some` carries the last word it gave OVER them, which is what a parent is
    /// handed when the turn their ending wakes says nothing at all - and `None` is a child that is
    /// not waiting. One field rather than a flag and a body, because the two are one fact.
    waiting: std::sync::Mutex<Option<String>>,
    /// The tree this child's branch lives in, when it has one. `finish_child_thread` reaps it
    /// once the child has failed: nothing else removes a refused, failed or killed child's tree, and
    /// a tree left behind is a copy of a branch that already holds the work.
    deliverable: std::sync::Mutex<Option<deliverable::Deliverable>>,
    /// Whether the answer the PARENT was handed was a failure. The reap reads this and not the
    /// slot's latest status: a later turn's error says nothing about the task it was started for.
    answer_failed: std::sync::atomic::AtomicBool,
    /// Whether the answer this slot settled with has been handed to a reader and dropped from the slot.
    /// One answer is 5-120 KB, and a handed-over answer is removed, or a tree would hold every child's whole
    /// output for the daemon's life. Cleared by each settlement: a second answer is a new debt.
    handed_over: std::sync::atomic::AtomicBool,
    /// This child's place under `[subagents]` caps, dropped at its first settlement or thread exit.
    permit: std::sync::Mutex<Option<super::admission::Permit>>,
    /// Whether the child is waiting for a place and has not opened yet: a kill then has no turn to interrupt.
    queued: std::sync::atomic::AtomicBool,
    /// Whether this child's ending has been claimed for the parent's hub, and whether a `stopping`
    /// row is still unanswered - the two flags in ONE byte. A slot is per child and the tree holds one
    /// per child for the daemon's life, so its size has a ceiling that
    /// `a_later_answer_the_record_keeps_is_not_kept_twice` reads; a third `AtomicBool` here would
    /// cross it for one bit.
    ///
    /// `ENDING_CLAIMED_BIT`: the child's `done` or `failed` has been said. A child that ran publishes
    /// its own as its turn ends; the thread's exit claims it for a child that never opened, and a
    /// second ending for one child would be a second row for one fact.
    ///
    /// `STOPPING_ROW_OPEN_BIT`: the parent's hub holds a row saying `stopping` that no terminal word
    /// has answered. `job_kill` sets it as it publishes that row, every terminal publish clears it,
    /// and the child's thread takes it at its exit to say the ending. NOT the same question as the
    /// claim: a child that answered and was stopped AFTERWARDS has its ending claimed and its row left
    /// hanging on `stopping`, which is the defect this bit exists for.
    ///
    /// `EXIT_DOOR_PAST_BIT`: the child's thread has made its LAST ask about an open `stopping` row
    /// and will never make another. A thread whose exit ran between the `stopping` row being spoken
    /// for and that row being published found the bit clear, said only its own terminal word, and
    /// left nothing to answer the row that landed after it - so the door that published it asks this
    /// bit and answers its own row.
    ending_flags: std::sync::atomic::AtomicU8,
    /// The spawn's prompt, normalised, so a second spawn of the same objective is refused.
    objective: Option<String>,
    /// The child's own process table, installed as soon as its harness exists so the PARENT can read
    /// what the child is holding (`job_list`, and the pane's jobs row). `None` while the child is
    /// still opening, for a child whose backend starts no processes, and once its thread has ended —
    /// which is why a slot with nothing here is skipped rather than drawn as a child holding nothing.
    processes: std::sync::Mutex<Option<std::sync::Arc<dyn letibot_tools::exec::ProcessHost>>>,
    /// R509: what the spawn's ANSWER has to add about where the child really went, when the door it
    /// asked for could not pay and the child was started on a sibling door of the same vendor. Set
    /// by `start` before the handle is handed back, read once by `task` (through
    /// [`letibot_tools::builtins::task::TaskRunner::moved_at_spawn`]) and never looked at again.
    spawn_note: std::sync::Mutex<Option<String>>,
}

/// `TaskSlot::ending_flags`: this child's terminal word (`done` or `failed`) has been said on the
/// parent's hub.
const ENDING_CLAIMED_BIT: u8 = 0b01;

/// `TaskSlot::ending_flags`: a `stopping` row is on the parent's hub and no terminal word has
/// answered it yet.
const STOPPING_ROW_OPEN_BIT: u8 = 0b10;

/// `TaskSlot::ending_flags`: the child's thread has asked about an open `stopping` row for the last
/// time, so nothing will answer one published after this.
const EXIT_DOOR_PAST_BIT: u8 = 0b100;

/// What a slot's answer becomes once a reader has it, and what a second reader falls back to when the
/// store holds no record of the child: the child's own session is where the text still is.
pub(crate) const ANSWER_HANDED_OVER: &str = "this answer was handed over and the tree does not keep a copy of it: \
     `transcript` with this handle reads the child's own session, which holds everything it said";

/// The handles one runner has handed out, with the slot each knocks on, in the order the
/// children were started.
pub(crate) type TaskSlots =
    std::sync::Arc<std::sync::Mutex<Vec<(String, std::sync::Arc<TaskSlot>)>>>;

/// The slots whose answer a reader has not been handed yet: the whole of what a tree still owes a
/// parent. Every other slot's body has been dropped - see [`TaskSlot::hand_over_answer`].
#[cfg(test)]
pub(crate) fn owed_answers(slots: &[(String, Arc<TaskSlot>)]) -> usize {
    slots.iter().filter(|(_, slot)| slot.holds_answer()).count()
}

/// A reader has this child's answer, so the slot stops holding it. `consumed` is the only door:
/// it is where the record is marked delivered, and dropping the body anywhere else would take a
/// child's answer away before anybody read it. A handle with no slot owes nothing and is silent.
pub(crate) fn release_delivered(slots: &[(String, Arc<TaskSlot>)], handle: &str) {
    if let Some((_, slot)) = slots.iter().find(|(h, _)| h == handle) {
        slot.hand_over_answer();
    }
}

impl TaskSlot {
    pub(crate) fn recorded(
        owner: &str,
        record: Option<crate::subagent_record::SubagentRecord>,
    ) -> TaskSlot {
        TaskSlot {
            record,
            ..TaskSlot::new(owner)
        }
    }

    pub(crate) fn new(owner: &str) -> TaskSlot {
        TaskSlot {
            record: None,
            slug: None,
            again: std::sync::Mutex::new(None),
            deliverable: std::sync::Mutex::new(None),
            state: std::sync::Mutex::new(letibot_tools::builtins::task::TaskStatus::Running {
                note: None,
                // The reading is attached where it is ASKED for, not settled here. A value
                // written once would be stale the moment the child was asked something more; see
                // [`HarnessTaskRunner::collect`].
                child: None,
            }),
            settled: std::sync::Condvar::new(),
            killed: std::sync::atomic::AtomicBool::new(false),
            stop_cause: std::sync::Mutex::new(None),
            answer_failed: std::sync::atomic::AtomicBool::new(false),
            owner: owner.to_string(),
            exited: std::sync::atomic::AtomicBool::new(false),
            parked: std::sync::atomic::AtomicBool::new(false),
            handed_over: std::sync::atomic::AtomicBool::new(false),
            again_durable: std::sync::atomic::AtomicBool::new(false),
            waiting: std::sync::Mutex::new(None),
            permit: std::sync::Mutex::new(None),
            queued: std::sync::atomic::AtomicBool::new(false),
            ending_flags: std::sync::atomic::AtomicU8::new(0),
            objective: None,
            processes: std::sync::Mutex::new(None),
            spawn_note: std::sync::Mutex::new(None),
        }
    }

    /// The sentence a spawn's answer carries about where the child was really started (R509), or
    /// `None` for a child that went where the caller asked.
    pub(crate) fn spawn_note(&self) -> Option<String> {
        self.spawn_note
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Recorded once, by the spawn that moved the door.
    pub(crate) fn set_spawn_note(&self, said: String) {
        *self.spawn_note.lock().unwrap_or_else(|e| e.into_inner()) = Some(said);
    }

    /// The child's place under the caps, held until it first settles or its thread ends.
    pub(crate) fn hold(&self, permit: super::admission::Permit) {
        *self.permit.lock().unwrap_or_else(|e| e.into_inner()) = Some(permit);
    }

    fn free_place(&self) {
        let permit = self.permit.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(permit);
    }

    /// Whether this child holds one of the tree's running places RIGHT NOW. A child that has
    /// answered gave its place back (`settle_with`), so a message that starts a turn of it has to
    /// win one: see [`HarnessTaskRunner::place_for_a_message`].
    pub(crate) fn holds_a_place(&self) -> bool {
        self.permit
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn mark_queued(&self, queued: bool) {
        self.queued
            .store(queued, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn is_queued(&self) -> bool {
        self.queued.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Claim the child's ending for the hub: `true` for the first caller and `false` after, so the
    /// turn's own ending and the thread's exit cannot both publish one.
    pub(crate) fn claim_ending(&self) -> bool {
        self.ending_flags
            .fetch_or(ENDING_CLAIMED_BIT, std::sync::atomic::Ordering::SeqCst)
            & ENDING_CLAIMED_BIT
            == 0
    }

    /// A row saying `stopping` is now on the parent's hub, unanswered. Set before that publish, so a
    /// thread that ends while it is in flight still sees it. See [`TaskSlot::ending_flags`].
    pub(crate) fn say_stopping_row(&self) {
        self.ending_flags
            .fetch_or(STOPPING_ROW_OPEN_BIT, std::sync::atomic::Ordering::SeqCst);
    }

    /// A terminal word has been said for this child: whatever `stopping` row was open is answered by
    /// it, and the thread's exit owes nothing. Called by every publish of `done` or `failed`.
    pub(crate) fn an_ending_has_been_said(&self) {
        self.ending_flags
            .fetch_and(!STOPPING_ROW_OPEN_BIT, std::sync::atomic::Ordering::SeqCst);
    }

    /// Whether the child's thread has made its last ask about an open `stopping` row: a row published
    /// after this one would be a word nothing answers. Set by
    /// [`HarnessTaskRunner::end_the_childs_thread`] once its own ask is done. See
    /// [`TaskSlot::ending_flags`].
    pub(crate) fn the_exit_door_has_passed(&self) -> bool {
        self.ending_flags.load(std::sync::atomic::Ordering::SeqCst) & EXIT_DOOR_PAST_BIT != 0
    }

    /// Said by the exit door once its ask is behind it - from here a `stopping` row spoken for has no
    /// other reader.
    pub(crate) fn say_the_exit_door_has_passed(&self) {
        self.ending_flags
            .fetch_or(EXIT_DOOR_PAST_BIT, std::sync::atomic::Ordering::SeqCst);
    }

    /// The thread's exit's question: is a `stopping` row still unanswered? `true` once, and the row
    /// is then spoken for, so a second exit or a second door adds no row.
    pub(crate) fn a_stopping_row_is_open(&self) -> bool {
        self.ending_flags
            .fetch_and(!STOPPING_ROW_OPEN_BIT, std::sync::atomic::Ordering::SeqCst)
            & STOPPING_ROW_OPEN_BIT
            != 0
    }

    #[cfg(test)]
    pub(crate) fn with_objective(mut self, prompt: &str) -> Self {
        self.objective = Some(super::admission::normalised_objective(prompt));
        self
    }

    /// The name a child answers to, for a fixture that has to hold one without spawning it: the
    /// field is the spawn's, and a test module is not inside this one.
    #[cfg(test)]
    pub(crate) fn with_slug(mut self, slug: &str) -> Self {
        self.slug = Some(slug.to_string());
        self
    }

    /// The tree this child was handed, recorded so a failure can leave it: see the field.
    pub(crate) fn set_deliverable(&self, d: Option<deliverable::Deliverable>) {
        *self.deliverable.lock().expect("task slot") = d;
    }

    /// Whether this child ended without an answer - the case whose tree nothing else reaps. The
    /// FIRST settlement and never a later one, which a `task_message` turn of a parked child makes.
    pub(crate) fn answer_failed(&self) -> bool {
        self.answer_failed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Drop this slot's answer body, keeping the state it settled with. A reader has the text, so what
    /// is left is the fact that the child answered and the sentence saying where to read it. A later
    /// turn's answer goes with it only where the record kept it: a slot is never the last copy.
    pub(crate) fn hand_over_answer(&self) {
        if self
            .again_durable
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            *self.again.lock().expect("task slot") = None;
        }
        let mut g = self.state.lock().expect("task slot");
        if let letibot_tools::builtins::task::TaskStatus::Done { answer, .. } = &mut *g
            && !self
                .handed_over
                .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            *answer = ANSWER_HANDED_OVER.to_string();
        }
    }

    /// Whether the body this slot settled with has been handed to a reader, so the text a second one
    /// is owed has to come from the child's record rather than from here.
    pub(crate) fn handed_over(&self) -> bool {
        self.handed_over.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn holds_answer(&self) -> bool {
        !self.handed_over()
            && matches!(
                &*self.state.lock().expect("task slot"),
                letibot_tools::builtins::task::TaskStatus::Done { .. }
            )
    }

    /// The child parked as store-only. Set before [`TaskSlot::mark_exited`], on the same thread.
    pub(crate) fn mark_parked(&self) {
        self.parked.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn is_parked(&self) -> bool {
        self.parked.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// This child's thread has ended, read by `stop_all`, the only caller that has to tell "already
    /// answered" from "still here". Set under the state lock and announced on its condvar, or a waiter
    /// would lose the wakeup; `wait_until_exited` is the other reader.
    pub(crate) fn mark_exited(&self) {
        let held = self.state.lock().expect("task slot");
        self.exited.store(true, std::sync::atomic::Ordering::SeqCst);
        self.settled.notify_all();
        drop(held);
        // The child's process table goes with it: the backend is closing, its jobs were stopped, and
        // an `Arc` kept here would outlive the thing it reads while the slot itself waits to be
        // collected. A parked child is no different — parked is store-only, with no backend to read.
        *self.processes.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.free_place();
    }

    pub(crate) fn has_exited(&self) -> bool {
        self.exited.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Hand the slot the child's process table, at the child's open. A replacement, not a first write
    /// only: a child reopened after a restart or a resume gets a new backend, and the listing must
    /// read that one.
    pub(crate) fn set_processes(
        &self,
        host: Option<std::sync::Arc<dyn letibot_tools::exec::ProcessHost>>,
    ) {
        *self.processes.lock().unwrap_or_else(|e| e.into_inner()) = host;
    }

    /// The child's process table, or `None` when there is nothing to read. Cloned so the caller can
    /// ask it without holding the slot.
    pub(crate) fn processes(&self) -> Option<std::sync::Arc<dyn letibot_tools::exec::ProcessHost>> {
        self.processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Block until this child's thread has ended, or `timeout` passes; `true` if it has. A child's thread
    /// is spawned detached, so nothing can join it and a caller about to let the process exit has to know
    /// it is gone: a child still inside `tokenize` when `exit()` finalizes takes SIGSEGV.
    pub(crate) fn wait_until_exited(&self, timeout: std::time::Duration) -> bool {
        let g = self.state.lock().expect("task slot");
        // Re-checks the flag while holding the mutex, which is what pairs with the locked
        // store in `mark_exited` to make the wakeup unlosable.
        let _ = self
            .settled
            .wait_timeout_while(g, timeout, |_| !self.has_exited())
            .expect("task slot");
        self.has_exited()
    }

    /// The daemon's own progress line for this child, kept while it runs, because a note on a settled
    /// subagent would overwrite its answer. It is the SPAWN's account of itself and not the child's last
    /// word, and what it is doing now is `child_reading`'s, asked at the moment it is wanted.
    pub(crate) fn note(&self, text: &str) {
        let mut g = self.state.lock().expect("task slot");
        if let letibot_tools::builtins::task::TaskStatus::Running { note, .. } = &mut *g {
            *note = Some(text.to_string());
        }
    }

    /// Marked before the interrupt goes out, so a settlement that arrives a microsecond
    /// later cannot be recorded as the child having answered. `by` is WHO stopped it - a person, its
    /// parent, a session above its parent, or the daemon closing the session it runs under - and the
    /// row keeps the word, which is what lets a resume tell an idle close from a person's stop.
    ///
    /// A cause already recorded as FINAL is never replaced. The order that needs it is a person's
    /// `job_kill` followed by the daemon's own sweep over the parent's children: the last writer
    /// would otherwise turn `person` into `daemon:close`, which is not final, and a child somebody
    /// stopped would come back on a resume.
    pub(crate) fn kill(&self, by: &StopBy) {
        // Decided under the lock, said outside it: the record's write must not be reached with a
        // slot lock held.
        let cause = {
            let mut held = self.stop_cause.lock().expect("stop cause");
            if held
                .as_deref()
                .is_none_or(|was| !StopBy::from_word(Some(was)).is_final())
            {
                *held = Some(by.as_word().into());
            }
            StopBy::from_word(held.as_deref())
        };
        self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
        // And the store hears it now, not when the turn winds down: a daemon that dies in
        // between must not bring back a child somebody stopped. The row gets the cause the SLOT
        // holds, which is not always the one this call brought.
        if let Some(record) = &self.record {
            record.killed(cause);
        }
    }

    /// WHO stopped this child, as its slot has it. A slot no stop marked has nobody behind it, and
    /// what settles it is the child's own turn ending.
    pub(crate) fn stop_cause(&self) -> StopBy {
        let held = self.stop_cause.lock().expect("stop cause");
        StopBy::from_word(held.as_deref())
    }

    pub(crate) fn was_killed(&self) -> bool {
        self.killed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Told to stop and not ended yet: what a reader is owed instead of *running*, for a child
    /// `job_kill` reached - one still opening its placement included (R519). A child that has
    /// settled or whose thread has ended is not stopping: it has stopped.
    pub(crate) fn stopping(&self) -> bool {
        self.was_killed() && !self.has_exited() && !self.has_settled()
    }

    /// The status as the slot holds it, for a test that has to assert a settlement happened  -
    /// or did not overwrite an earlier one. `collect` is the real reader.
    #[cfg(test)]
    pub(crate) fn status(&self) -> letibot_tools::builtins::task::TaskStatus {
        self.state.lock().expect("task slot").clone()
    }

    /// What this slot settled with, or `None` while it is still `Running` - the reading a door that
    /// draws the child's row takes, and the one that tells a wait from an answer.
    pub(crate) fn settled_status(&self) -> Option<letibot_tools::builtins::task::TaskStatus> {
        match &*self.state.lock().expect("task slot") {
            letibot_tools::builtins::task::TaskStatus::Running { .. } => None,
            other => Some(other.clone()),
        }
    }

    /// Settle a slot nobody has settled: the spawning thread's last word for a refusal that returned
    /// before its guard existed. A slot already settled keeps what it has, because that came from the
    /// child's own path and is the truer answer.
    pub(crate) fn settle_if_running(&self, status: letibot_tools::builtins::task::TaskStatus) {
        let running = matches!(
            *self.state.lock().expect("task slot"),
            letibot_tools::builtins::task::TaskStatus::Running { .. }
        );
        if running {
            self.settle(status);
        }
    }

    pub(crate) fn settle(&self, status: letibot_tools::builtins::task::TaskStatus) {
        self.settle_with(status, true, true);
    }

    /// A turn after the answer settled the slot: the record keeps the first outcome and the later
    /// answer, which `spoke_again` writes.
    pub(crate) fn settle_later(&self, status: letibot_tools::builtins::task::TaskStatus) {
        self.settle_with(status, false, true);
    }

    /// The child's turn ended over jobs it still holds: it has NOT answered, and `note` is the wait.
    /// `said` is what it said over them, kept because the turn a job's ending wakes may say nothing,
    /// and an empty answer would read to a parent as *nothing done*. The record is not moved (the
    /// run is still running) and the child keeps its place under the caps: it is alive and reachable,
    /// only blocked on work it started.
    pub(crate) fn settle_waiting(&self, note: String, said: String) {
        *self.waiting.lock().expect("task slot") = Some(said);
        self.settle_with(
            letibot_tools::builtins::task::TaskStatus::Running {
                note: Some(note),
                child: None,
            },
            false,
            false,
        );
    }

    /// Still waiting, after a turn that ran: the same wait, with whatever the child has said since.
    /// A silent turn does not take away the last word it gave over the job - that word is the answer
    /// the parent is handed if the turn a job's ending wakes says nothing.
    pub(crate) fn wait_again(&self, note: String, said: Option<String>) {
        let said = said
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.waiting_answer())
            .unwrap_or_default();
        self.settle_waiting(note, said);
    }

    /// Is the `Running` this slot holds the WAIT (its turn ended over a job) rather than a turn?
    pub(crate) fn waiting_on_a_job(&self) -> bool {
        self.waiting.lock().expect("task slot").is_some()
    }

    /// The last word the child gave over the job it is waiting on, or `None` when it is not waiting.
    pub(crate) fn waiting_answer(&self) -> Option<String> {
        self.waiting.lock().expect("task slot").clone()
    }

    /// Whether a later turn of this child is owed to the parent: its first turn ended, either in an
    /// answer (`has_settled`) or in the wait a job left it on. `has_settled` alone answers `false`
    /// for a waiting child, and the turn a job's ending wakes would then be read as the hold's own
    /// and never settle - the slot would say *waiting* about a job that ended.
    pub(crate) fn news_is_a_later_turn(&self) -> bool {
        self.has_settled() || self.waiting_on_a_job()
    }

    fn settle_with(
        &self,
        status: letibot_tools::builtins::task::TaskStatus,
        record: bool,
        place: bool,
    ) {
        // Any settlement that is not the wait itself ends the wait: the child has answered or failed,
        // and a sentence about the job it was blocked on is not true of it any more.
        if !matches!(
            status,
            letibot_tools::builtins::task::TaskStatus::Running { .. }
        ) {
            self.waiting.lock().expect("task slot").take();
        }
        let status = self.as_settled(status);
        // The record moves with the slot, from this one place every first settlement passes
        // through - see `SubagentRecord::settled` for the one judgement it makes (a stop during
        // an orderly shutdown is the daemon's ending, not the child's).
        if let Some(record) = self.record.as_ref().filter(|_| record) {
            record.settled(
                &status,
                self.killed.load(std::sync::atomic::Ordering::SeqCst),
                self.stop_cause(),
            );
        }
        let mut g = self.state.lock().expect("task slot");
        // The first settlement is the answer the parent was handed; a parked child's later turn
        // overwrites the slot and must not turn the tree that answer named into debris.
        if matches!(
            *g,
            letibot_tools::builtins::task::TaskStatus::Running { .. }
        ) {
            self.answer_failed.store(
                matches!(
                    status,
                    letibot_tools::builtins::task::TaskStatus::Failed { .. }
                ),
                std::sync::atomic::Ordering::SeqCst,
            );
        }
        // A settlement is a debt to whoever reads it, so the previous answer's release does not
        // carry over: a child that answers again is owed again.
        self.handed_over
            .store(false, std::sync::atomic::Ordering::SeqCst);
        *g = status;
        drop(g);
        self.settled.notify_all();
        // A child that has answered no longer holds a running place; its later turns are not capped.
        // A waiting child does: it is alive, reachable, and holding its own turn's place.
        if place {
            self.free_place();
        }
    }

    /// What a settlement becomes on this slot: the kill rule alone, so `say` applies it before adding
    /// the dirty-worktree line, which a replaced `Done` would lose. A `Killed` is not replaced: it
    /// already says what died under the turn.
    pub(crate) fn as_settled(
        &self,
        status: letibot_tools::builtins::task::TaskStatus,
    ) -> letibot_tools::builtins::task::TaskStatus {
        match status {
            letibot_tools::builtins::task::TaskStatus::Done { .. }
                if self.killed.load(std::sync::atomic::Ordering::SeqCst) =>
            {
                letibot_tools::builtins::task::TaskStatus::Failed {
                    why: STOPPED_NOT_AN_ANSWER.into(),
                }
            }
            other => other,
        }
    }

    /// Has the turn this slot answers for ended? Until it has, a turn the child runs belongs to
    /// the hold (or to its first turn) and is not news of its own - see [`TaskSlot::again`]. `false`
    /// for a child WAITING on a job too: its turn ended, and it has answered nothing, so a door that
    /// wants *is a later turn owed* asks [`TaskSlot::news_is_a_later_turn`] instead.
    pub(crate) fn has_settled(&self) -> bool {
        !matches!(
            *self.state.lock().expect("task slot"),
            letibot_tools::builtins::task::TaskStatus::Running { .. }
        )
    }

    /// A turn of the child AFTER the settled one answered `answer`: kept for `task_result`, which
    /// would otherwise hand a parent the first answer for ever under the name of its last word. The
    /// record goes with it, because the daemon that heard this one may not be the one asked next.
    pub(crate) fn spoke_again(&self, answer: &str) {
        // Written down first, because whether that worked is what the slot's own copy is for.
        let durable = self
            .record
            .as_ref()
            .is_some_and(|r| r.answered_again(answer));
        self.again_durable
            .store(durable, std::sync::atomic::Ordering::SeqCst);
        *self.again.lock().expect("task slot") = Some(answer.to_string());
    }

    /// How many later answers the slot keeps.
    #[cfg(test)]
    pub(crate) fn answers_kept(&self) -> usize {
        usize::from(self.again.lock().expect("task slot").is_some())
    }

    /// The bytes of what the child said that this slot still holds: the answer it settled with and
    /// the newest later one. A bound on a tree's retention is read from here, because a flag can say
    /// *dropped* while the body is still in the slot.
    #[cfg(test)]
    pub(crate) fn body_bytes(&self) -> usize {
        let settled = match &*self.state.lock().expect("task slot") {
            letibot_tools::builtins::task::TaskStatus::Done { answer, .. } => answer.len(),
            _ => 0,
        };
        settled
            + self
                .again
                .lock()
                .expect("task slot")
                .as_ref()
                .map_or(0, String::len)
    }

    /// The newest answer of the child's later turns, `None` for a child that has run none.
    pub(crate) fn newest_again(&self) -> Option<String> {
        self.again.lock().expect("task slot").clone()
    }

    /// The child's name, for a settlement raised from another thread - `later_turn` reads the
    /// field itself, and the daemon's worker has only the slot.
    pub(crate) fn name(&self) -> Option<String> {
        self.slug.clone()
    }
}

/// How a child stopped while it was opening settles: it never ran a turn.
pub(crate) const STOPPED_BEFORE_ITS_TURN: &str =
    "stopped by `job_kill` while it was opening, before its first turn ran — this is not an answer";

/// How a child stopped while it WAITED on a job it started settles: the wait was never answered, so
/// there is no answer to hand up.
pub(crate) const WAITING_WHEN_STOPPED: &str =
    "stopped while it was waiting on a job it started — this is not an answer";

/// How a child `job_kill` reached settles when nothing about its ending says more: it has no answer,
/// whichever turn it was stopped in. The one sentence for the case, so `as_settled` and the row the
/// thread's exit publishes cannot drift apart in wording.
pub(crate) const STOPPED_NOT_AN_ANSWER: &str = "stopped by `job_kill` — this is not an answer";

/// What `kill` says of the messages a child that never started took with it.
fn dropped_with_it(dropped: usize) -> String {
    if dropped == 0 {
        String::new()
    } else {
        format!(" The {dropped} message(s) sent to it were dropped with it.")
    }
}

/// What `kill` says of a child it stopped before its session opened. The opening is ABORTED at
/// once - the copy, the boot and the checkout's send look for the stop at each step they can leave
/// - so this is not "it will end later": it is ending now (R519).
fn stopped_while_opening(handle: &str) -> String {
    format!(
        "`{handle}` was still opening, so it is stopped now: the copy, the boot and the checkout \
         its placement was making are being torn down instead of carried to the end, and it never \
         runs a turn. Nothing is copied back from it. `task_result` on it says it is stopping, and \
         then that it was stopped rather than answered."
    )
}

/// A child's state word from the moment `job_kill` reaches it until it ends: the answer to a reader
/// that would otherwise be told `running` about work that is over (`TaskSlot::stopping`).
pub(crate) const STOPPING_STATE: &str = "stopping";

pub(crate) fn finish_child_thread(
    slot: &TaskSlot,
    ran: Result<String, String>,
    registry: &letibot_sessionlog::registry::Registry,
) {
    if let Err(why) = ran {
        slot.settle_if_running(letibot_tools::builtins::task::TaskStatus::Failed { why });
    }
    // A failed child's tree is debris: the branch keeps whatever it committed, and the removal
    // keeps a tree that still holds uncommitted work, so nothing that matters goes. A stop during
    // an orderly shutdown is not the child's ending: the next daemon resumes it INTO this tree.
    if slot.answer_failed() && !registry.is_stopping() {
        let d = slot.deliverable.lock().expect("task slot").clone();
        let _ = deliverable::reap_failed(d.as_ref());
    }
}

/// One child's answer, settled exactly once, whatever path the turn takes out of the call: a settlement
/// that never fires leaves a parent waiting for ever, and a second lets a later failure overwrite the real
/// answer. So it belongs to a guard, and `Drop` covers every path that did not speak.
pub(crate) struct AnswerOnce<'a> {
    slot: &'a TaskSlot,
    said: std::cell::Cell<bool>,
    /// The worktree whose branch is this child's deliverable, when it has one, read at the moment of
    /// settlement so EVERY ending the parent is handed carries the dirty-tree line at its top.
    deliverable: Option<deliverable::Deliverable>,
}

impl<'a> AnswerOnce<'a> {
    pub(crate) fn new(slot: &'a TaskSlot) -> Self {
        AnswerOnce {
            slot,
            said: std::cell::Cell::new(false),
            deliverable: None,
        }
    }

    /// The same guard for a child whose branch is its deliverable.
    pub(crate) fn with_deliverable(mut self, d: Option<deliverable::Deliverable>) -> Self {
        self.deliverable = d;
        self
    }

    /// The first answer is the answer. A later one is another path out of the same call, not
    /// a second opinion about how the turn went.
    pub(crate) fn say(&self, status: letibot_tools::builtins::task::TaskStatus) {
        if self.said.replace(true) {
            return;
        }
        self.slot.settle(self.with_the_line(status));
    }

    /// The ending turn left jobs still open, so this is not an answer at all: it is the wait, and the
    /// child's own words over the work go with it. Under the same once-only guard, so every path out
    /// of the call after this one stays silent rather than overwriting a wait with an ending.
    pub(crate) fn say_waiting(&self, open: &[String], said: &str) {
        if self.said.replace(true) {
            return;
        }
        self.slot
            .settle_waiting(waiting_where(open), said.to_string());
    }

    /// The settlement as the parent will read it: the kill rule first, then - for a worktree
    /// child whose tree is dirty - the line naming what its branch does not hold.
    pub(crate) fn with_the_line(
        &self,
        status: letibot_tools::builtins::task::TaskStatus,
    ) -> letibot_tools::builtins::task::TaskStatus {
        use letibot_tools::builtins::task::TaskStatus;
        let d = self.deliverable.as_ref();
        if d.is_none() {
            return status;
        }
        match self.slot.as_settled(status) {
            TaskStatus::Done { answer, child } => TaskStatus::Done {
                answer: deliverable::with_the_line(d, &answer),
                child,
            },
            TaskStatus::Killed { answer, why } => TaskStatus::Killed {
                answer: deliverable::with_the_line(d, &answer),
                why,
            },
            TaskStatus::Failed { why } => TaskStatus::Failed {
                why: deliverable::with_the_line(d, &why),
            },
            other => other,
        }
    }
}

impl Drop for AnswerOnce<'_> {
    fn drop(&mut self) {
        if !self.said.get() {
            self.slot.settle(
                self.with_the_line(letibot_tools::builtins::task::TaskStatus::Failed {
                    why: "this subagent's turn ended without saying how it went — the record is \
                          short of an answer, not in possession of one"
                        .into(),
                }),
            );
        }
    }
}

/// A message from another session, in the words the receiver reads: one function, because two doors
/// deliver it and a session that could tell which door would be reading the machinery. A running turn
/// takes it at its next round boundary; a session between turns has one started for it.
pub fn message_from_a_session(from: &str, text: &str, mine: Option<&str>) -> String {
    match mine {
        // the tag is the relation and the id was the daemon's - a child has one parent
        // and cannot act on a session id.
        Some(parent) if parent == from => format!("[parent] {text}"),
        _ => format!("message from session `{from}`: {text}"),
    }
}

/// What a child does with a command that reached its queue between turns: a free function, so the
/// decision is readable and testable without a model, a hub or a socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildCommand {
    /// Answer it: this is the operator or a head asking the child something, and a child is an agent with
    /// a session of its own, so the answer is a turn whether it lands mid-turn or between.
    Answer,
    /// The operator answered a row's question on this child's board - applied here, where the
    /// board lives, and the line it makes is a turn (see [`crate::operator_ask`]).
    AnswerTodo,
    /// Hear it: a parent's message with no turn to steer it into, so the child's own turn is STARTED for
    /// it. A message that is queued must be heard.
    Hear,
    /// Leave, and stop this session's children on the way out. See [`ChildCommand::Stop`].
    Leave(&'static str),
    /// A stop, and a stop walks the subtree downward. See the supervision invariant on
    /// [`HarnessTaskRunner`]: a parent owns its children's lifecycle, so the last thing this
    /// session does is stop what it started, and then it goes.
    Stop,
    /// `/clear`, answered on the thread that owns this child's harness - a fresh
    /// conversation for the child, with its board, jobs, children and parent kept. No turn runs.
    Clear,
    /// `/nag` - the other slash verb a child answers itself, because the clock it moves lives
    /// on this thread (`ChildTurns::nag`) and nowhere else. A child is a session, and the
    /// operator's pause is per session: see [`crate::nag_pause`].
    Nag,
    /// `/models …` - the model answering this child, or the one its OWN subagents run on. A child is
    /// a session with a model of its own, so `/models` typed while looking at it is about that
    /// conversation and has to be answered here; refused as a door it does not own, it was a verb the
    /// operator could not use where they were standing.
    Models,
    /// `models cancel` - the status row's word for a switch THIS child has pended for a moment. The
    /// pending switch is a field of the harness on this thread, and the head draws that row for any
    /// session it is looking at, a child included: a word drawn at a child whose door refused it
    /// would be a word that does nothing.
    ModelsCancel,
    /// A seat's `leticode_mode` asked for THIS child's own approval point. Answered on this thread,
    /// because the point is this session's: leaving it was the R402 report - the command sat in the
    /// child's queue, no `ModeSettled` ever came, and the seat answered "nobody answered within 120
    /// seconds" about the one move that asks nobody at all.
    ModeAsk,
    /// The answer to a confirmation this child opened. The same door as [`ChildCommand::ModeAsk`]
    /// on the other side of the card: a child that can be asked must be answerable, or the card it
    /// put up can only be watched.
    ModeConsent,
    /// The asker stopped waiting for [`ChildCommand::ModeAsk`]'s card and takes its question back
    /// (R405). A refusal, run on the child's own thread like the ask was.
    ModeWithdraw,
    /// `/mode` typed in a head on this child's own conversation, with no consent claimed. The point
    /// a child holds is its own the moment anybody sets it, and the parent's ceiling is enforced by
    /// the move itself, not by refusing the door.
    ModeSet,
}

/// What this child does with one command. `voice` is read for one rule only: of the mode door's
/// four words, the CONSENT is a person's; every other word is the same whatever the sender is.
pub(crate) fn child_command(kind: &letibot_sessionlog::CommandKind, voice: &Voice) -> ChildCommand {
    use letibot_sessionlog::CommandKind as K;
    match kind {
        K::Prompt { .. } => ChildCommand::Answer,
        // The operator answered a question on this child's board - the child's board is
        // this thread's, so the answer is applied here and the turn it makes runs here.
        K::AnswerTodo { .. } => ChildCommand::AnswerTodo,
        // An interrupt IS this child's stop, whether or not a turn is running: a running turn takes its own
        // interrupt through the steering poll, so what arrives here is a parent stopped while this child sat
        // between turns with children of its own still computing.
        K::Interrupt { .. } => ChildCommand::Stop,
        // A message is a turn when there is no turn to steer. What must not change is who is speaking:
        // answering it as a prompt would put the parent's words in the operator's mouth and let them
        // authorise, which is why this is a variant of its own rather than `Answer`.
        K::Message { .. } => ChildCommand::Hear,
        // `/clear` is a slash verb a child answers itself: a clear is about THIS conversation's history,
        // and everything it keeps lives in the harness this thread owns.
        K::Slash { line }
            if matches!(
                crate::slash::Slash::parse(line),
                crate::slash::Slash::Clear { .. }
            ) =>
        {
            ChildCommand::Clear
        }
        // And `/nag`, for the same reason: the clock it moves is this thread's.
        K::Slash { line }
            if matches!(
                crate::slash::Slash::parse(line),
                crate::slash::Slash::Nag(_)
            ) =>
        {
            ChildCommand::Nag
        }
        // `/models`: what answers THIS child, and what its own subagents run on. Both are this
        // harness's fields and this session's row, and the thread that owns the harness is here.
        K::Slash { line }
            if matches!(
                crate::slash::Slash::parse(line),
                crate::slash::Slash::Models | crate::slash::Slash::ModelsSet { .. }
            ) =>
        {
            ChildCommand::Models
        }
        // And its cancel. The row that carries the word is drawn for a child exactly as for a root,
        // and the switch it calls off is this child's own.
        K::Slash { line }
            if matches!(
                crate::slash::Slash::parse(line),
                crate::slash::Slash::ModelsCancel
            ) =>
        {
            ChildCommand::ModelsCancel
        }
        // A child owns its OWN approval point, so the two halves of that door are answered here:
        // the ask a seat makes (`leticode_mode`) and the answer a head gives it. A `Mode` with
        // `consented: true` is NOT here and falls to the arm below: the invariant on
        // `HarnessTaskRunner` is that a child may not widen itself, and a consent claimed in one
        // session's name is that session's to apply - not this one's.
        K::ModeConfirm { .. } => ChildCommand::ModeAsk,
        // Only a PERSON's answer crosses this one (R486's rule, `waiting::a_persons_head`): a seat's
        // program types as the operator on the socket, and `letibot-browser` does too while it
        // decides nothing at all, so `is_operator` is the wrong question here. `answer_mode_confirm`
        // checks which heads were asked and never whose, so the refusal is made where the voice is
        // still known, and not inside that door.
        K::ModeConsent { .. } if voice.a_person_typed() => ChildCommand::ModeConsent,
        K::ModeWithdraw { .. } => ChildCommand::ModeWithdraw,
        K::Mode {
            consented: false, ..
        } => ChildCommand::ModeSet,
        // The rest is a session's own machinery - a compaction, a re-seat, a claimed consent, the
        // operator's door - and a child inherits all of it from its parent rather than owning a copy.
        _ => ChildCommand::Leave("a door a child does not own"),
    }
}

/// Whether this `/models NAME` line at a child is the one a parent's own switch forwarded here -
/// `tell_the_children` for `--subagents`, `task_model` for one child - which is the case the child
/// must NOT ask about. A forwarding names its author in the identity the daemon submits it under
/// (`agent:<the parent's session id>`), and the parent asked once and chose; the operator's own
/// line, typed at the child or sent by a seat's program, is a question at the child as it is at a root.
pub(crate) fn a_parents_models_line(identity: &str, parent: Option<&str>) -> bool {
    parent.is_some_and(|p| identity == format!("agent:{p}"))
}

/// What a subagent's head is told about a command the child does not run - pure, for the
/// reason [`child_command`] is: what it says is asserted without a daemon.
pub(crate) fn child_leave_said(
    sub_id: &str,
    kind: &letibot_sessionlog::CommandKind,
    why: &str,
) -> String {
    use letibot_sessionlog::CommandKind as K;
    let what = match kind {
        K::OperatorShell { line, .. } => format!("`{line}`"),
        K::Slash { line } => format!("`{line}`"),
        other => format!("a `{}` command", other.verb()),
    };
    // The one refused command whose reason is not *a child's parent owns it*: this door IS the
    // child's, and what stopped it is who the answer came from. Saying "its parent's" would send the
    // operator to the parent session for a card only they can answer, where they are already standing.
    if matches!(kind, K::ModeConsent { .. }) {
        return format!(
            "{what} was not run in {sub_id}: a mode confirmation is answered by a person in a \
             head, and this one came from a program. Nothing was changed — the card is still \
             open, and answering it there is the way."
        );
    }
    format!(
        "{what} was not run in {sub_id}: it is {why}. A subagent's compaction, `!` line, slash \
         commands and todo edits are its parent's, and so is a consent claimed for a wider point \
         — its OWN approval point it answers for, and answers here. Send this to the parent \
         session, or ask this one in words."
    )
}

/// The sentence a session leaves about the children it stopped on the way down, or `None` when it had
/// none. Pure, so what a stop SAYS is asserted without a daemon, and one function because three callers
/// write it. A refusal is named, not counted away.
pub(crate) fn children_stopped_notice(
    results: &[(String, Result<String, String>)],
) -> Option<String> {
    if results.is_empty() {
        return None;
    }
    let mut stopped = Vec::new();
    let mut refused = Vec::new();
    for (handle, said) in results {
        match said {
            Ok(_) => stopped.push(handle.clone()),
            Err(why) => refused.push(format!("`{handle}` — {why}")),
        }
    }
    let mut out = String::new();
    if !stopped.is_empty() {
        out.push_str(&format!(
            "stopping this session stopped the {} subagent(s) it was still running, before \
             stopping itself: {}. They stop their own children in turn, so the whole subtree \
             goes; `task_result` on any of them says it was stopped.",
            stopped.len(),
            stopped.join(", ")
        ));
    }
    if !refused.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "{} subagent(s) could NOT be stopped and are still running:\n  {}",
            refused.len(),
            refused.join("\n  ")
        ));
    }
    Some(out)
}

/// Stop every child this session owns, and say so on its own log: the downward edge of a supervision
/// tree, one function for the doors a stop arrives through, so a stop cannot mean different things
/// at different doors. It publishes on this session's hub, where the reader looking at it will see.
/// `by` is the door's own cause, passed down to every child's row: a person's `job_kill` on a child
/// and the daemon's closing of the session it ran under are not the same act, and the row is the
/// only place that can say which one it was.
pub(crate) fn stop_children_first(
    runner: Option<&Arc<dyn letibot_tools::builtins::task::TaskRunner>>,
    hub: &Hub,
    by: StopBy,
) -> Option<String> {
    let runner = runner?;
    let said = children_stopped_notice(&runner.stop_all(by))?;
    hub.warn("subagents_stopped", said.clone());
    Some(said)
}

/// Say what a child left, on the session that owns it, when the child settles after its answer was given.
/// The answer is the model's channel and closed; this is the operator's, a warning the head draws at the child's row. Not silence, because a leftover named only in a registry about to drop is not named.
pub(crate) fn say_a_childs_estate(hub: Option<Arc<Hub>>, sub_id: &str, said: &str) {
    let Some(hub) = hub else {
        return;
    };
    hub.warn(
        "subagent_left_over",
        format!("what `{sub_id}` left when it ended: {said}"),
    );
}

/// A child that ends while its own children are still on their task stops them; `None`, and nothing is
/// stopped, when none is. A child that answers holds for its children, but one whose turn FAILS has no
/// answer to hold, and its children would run on with nobody left to report to. The grandchildren's
/// cause is `Parent`: the session that owns them ended, and they end with it.
pub(crate) fn a_child_that_ends_stops_its_own(
    runner: Option<&Arc<dyn letibot_tools::builtins::task::TaskRunner>>,
    hub: &Hub,
) -> Option<String> {
    if runner?.unsettled_children() == 0 {
        return None;
    }
    stop_children_first(runner, hub, StopBy::Parent)
}

/// A child's own turns after the task it was spawned for, and the door its parent's stop comes through.
/// The door is the one the first prompt came through, since a child's turn IS that call, and the loop
/// also holds the idle plan-check, on the one thread that may drive the harness.
pub(crate) fn serve_child(
    sub: &mut Harness,
    hub: &Hub,
    sub_id: &str,
    mut turns: ChildTurns,
) -> ChildExit {
    serve_child_with(sub, hub, sub_id, &mut turns, None)
}

/// The one exit every subagent thread takes: closes the child's hub and removes the session from
/// the registry however `run_to_completion` leaves. A `Drop` rather than a call at each return, because
/// the exits are `?`s and early returns and the defect this replaces was an exit that forgot.
pub(crate) struct ChildSessionGuard<'a> {
    registry: &'a Arc<letibot_sessionlog::registry::Registry>,
    trees: &'a super::trees::Trees,
    id: &'a str,
}

impl Drop for ChildSessionGuard<'_> {
    fn drop(&mut self) {
        self.registry.remove(self.id);
        // And this session's place in the daemon's tree table: it is nobody's parent while it has
        // no harness, and a child that reopens puts its entry back.
        self.trees.forget(self.id);
    }
}

/// A spawned session, announced before it exists. Held by the child's own thread, so the announcement
/// ends where the spawn does: an open that succeeded spent it already, and one that failed, or a thread
/// that panicked, withdraws it here, which is the shape `ChildSessionGuard` exists for.
pub(crate) struct SpawnAnnounced {
    registry: Arc<letibot_sessionlog::registry::Registry>,
    id: String,
}

impl Drop for SpawnAnnounced {
    fn drop(&mut self) {
        self.registry.spawn_settled(&self.id);
    }
}

/// Why a child's serving loop ended - the three exits of [`serve_child_under`], told apart
/// because one of them is not an end: a PARKED child is in the store and comes back on the next
/// prompt (`Config::child_park_after`), while a stopped or closed one is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildExit {
    /// The hub closed: the daemon is going away, or the session was removed.
    Closed,
    /// A stop reached it between turns; its children were stopped first.
    Stopped,
    /// Idle past the park window with nothing alive under it - parked as store-only. See
    /// `Config::child_park_after` for the policy and what reopens it.
    Parked,
    /// Held for something under it, and that thing is gone - the hold's own end
    /// ([`ChildHold`]): the caller now gives the child's newest answer.
    Settled,
}

/// What a child's serving loop stays up for after its answer, when it stays up at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildHold {
    /// Its own children, until none is left unsettled.
    Children,
    /// The jobs it backgrounded in its VM, until none is running: the VM goes down with the
    /// turn, so a job left in it dies there unread and unreported.
    Jobs,
    /// A first turn parked on a provider limit, until the park is lifted: the turn is resumed on
    /// the fallback model or after the reset, and its answer is the child's answer.
    Limit,
}

impl ChildHold {
    /// Whether the hold is over, from the three facts it is about. The jobs half asks what is still
    /// OWED as well: a settlement queued, held or rung is the turn that names the job's exit, and
    /// the VM must not close over an ending the child never read.
    fn over(self, sub: &Harness, hub: &Hub) -> bool {
        let children = sub.unsettled_children();
        let jobs = sub.live_jobs();
        // Queued, held for a wake that is coming, or taken for a turn not yet begun - or not
        // queued yet: a job's process exits before its watcher pushes, so a watched job is owed.
        let owed = hub.work_pending()
            || sub.job_watchers().is_some_and(|w| {
                let f = w.activity_facts();
                f.pending
                    || f.held > 0
                    || f.in_flight
                    || w.watching_now()
                        .iter()
                        .any(|(_, kind, _)| *kind == crate::jobwatch::BackgroundKind::Job)
            });
        if self == ChildHold::Limit {
            return sub.limit_park().is_none() && !owed;
        }
        hold_is_over(self, children, jobs, owed)
    }
}

/// [`ChildHold::over`] as arithmetic over the facts, so the decision is a thing a test can state
/// without a VM, a job or a daemon.
pub(crate) fn hold_is_over(hold: ChildHold, children: usize, jobs: usize, owed: bool) -> bool {
    match hold {
        ChildHold::Children => children == 0,
        ChildHold::Jobs => jobs == 0 && !owed,
        ChildHold::Limit => !owed,
    }
}

/// How many times one child's ending turn is turned back for the jobs it started: the plan
/// check's own bound, one. The same notice is news once, and after that a third insistence is a
/// model call spent saying what the answer already says - so the answer goes up naming them.
pub const JOBS_TURN_BACKS: u32 = 1;

/// One job as every sentence about a child's jobs names it: `` `tests · j41` (`cargo test
/// --release`, 4m12s) `` - the handle, what it runs, and how long it has run. One function because
/// the held row, the turn-back and the answer name the same job and must not spell it three ways.
pub fn open_job_clause(j: &letibot_tools::exec::JobView) -> String {
    let command: String = j
        .command
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(80)
        .collect();
    format!(
        "`{}` (`{command}`, {})",
        j.label(),
        human_secs(j.elapsed.as_millis() as u64)
    )
}

/// The running jobs as one phrase, or `None` when nothing is running: the list every sentence
/// below is built from, so the three of them cannot disagree about what is open.
pub fn open_jobs_clause(jobs: &[letibot_tools::exec::JobView]) -> Option<String> {
    (!jobs.is_empty()).then(|| {
        jobs.iter()
            .map(open_job_clause)
            .collect::<Vec<_>>()
            .join(", ")
    })
}

/// The message a child is turned back with, or `None` when nothing it started is still running:
/// each job named, and the fact that the child is already held for it. Since the hold
/// ([`waiting_on_jobs`]) a child that ends its turn over a job is NOT finished - its answer is kept
/// back until the job ends and it replies again - so the notice must not tell it to wait or to
/// answer again: doing nothing is the wait (R513, mac1 #4522). `seat` is what this child holds, so
/// the one verb it may be told about (`job_kill`) is said only where it has it.
pub fn jobs_open_notice(
    jobs: &[letibot_tools::exec::JobView],
    seat: letibot_tools::runtime::Seat,
) -> Option<String> {
    let list = open_jobs_clause(jobs)?;
    let kill = match seat.job_kill {
        true => format!(
            " If the work is not worth waiting for, `job_kill` {} ends it.",
            jobs.iter()
                .map(|j| format!("`{}`", j.id.0))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        false => String::new(),
    };
    Some(format!(
        "[subagent jobs] this turn ended with {} background job(s) it started still running: \
         {list}. You are held: nothing to do - you are woken when it ends, and your answer goes up \
         then, so do not answer now.{kill}",
        jobs.len()
    ))
}

/// Whether this ending is turned back, and with what: the budget and the metronome in one place.
/// A notice the child has already had is not said twice, and once [`JOBS_TURN_BACKS`] is spent
/// the answer stands - [`open_jobs_answer_line`] is what carries them then.
pub fn turn_back_for_jobs(
    jobs: &[letibot_tools::exec::JobView],
    left: &mut u32,
    told: &mut Option<String>,
    seat: letibot_tools::runtime::Seat,
) -> Option<String> {
    let notice = jobs_open_notice(jobs, seat)?;
    if *left == 0 || told.as_deref() == Some(notice.as_str()) {
        return None;
    }
    *left -= 1;
    *told = Some(notice.clone());
    Some(notice)
}

/// The line a child's answer carries when jobs it started are still running - the bound spent, or
/// a job it started in its turned-back turn: the parent is told which work the answer leaves behind.
pub fn open_jobs_answer_line(jobs: &[letibot_tools::exec::JobView]) -> Option<String> {
    let list = open_jobs_clause(jobs)?;
    Some(format!(
        "[subagent jobs] {} job(s) this child started were still running when it answered: {list}. \
         Nothing has reported their ending - wait on them or kill them yourself if the work matters.",
        jobs.len()
    ))
}

/// The row a parent reads for a child that answered and is held for the jobs it started, or `None`
/// when it holds nothing. The state is `held`, so the head draws the row and names the jobs on it.
pub fn held_said(jobs: &[letibot_tools::exec::JobView]) -> Option<String> {
    open_jobs_clause(jobs).map(|list| format!("answered - held for {list}"))
}

/// The handles of what a child still holds, as every sentence about the wait names them: four and
/// then a count, because a child can background a hundred and a status line is one line.
fn named_handles(open: &[String]) -> String {
    const SHOWN: usize = 4;
    let mut named: Vec<String> = open.iter().take(SHOWN).map(|h| format!("`{h}`")).collect();
    if open.len() > SHOWN {
        named.push(format!("and {} more", open.len() - SHOWN));
    }
    named.join(", ")
}

/// The wait, in words: `waiting on 1 job(s) it started: `j41``. The one spelling, so the note on a
/// status, the row the head draws and the parent's `task_result` cannot describe one child three ways.
pub fn waiting_where(open: &[String]) -> String {
    format!(
        "waiting on {} job(s) it started: {}",
        open.len(),
        named_handles(open)
    )
}

/// The row a parent's head draws for a child whose turn ended over jobs it still holds, or `None`
/// for one that holds nothing. `held` is the state word the tree already uses for exactly this - a
/// child that has not finished and is not idle, with the work it is blocked on named on the row.
pub fn waiting_said(open: &[String]) -> Option<String> {
    (!open.is_empty()).then(|| waiting_where(open))
}

/// The status a child that still holds work is described by: it has NOT answered - it is waiting on
/// what it started. `None` when nothing is open, which is a child that has finished.
pub fn waiting_on_jobs(open: &[String]) -> Option<letibot_tools::builtins::task::TaskStatus> {
    (!open.is_empty()).then(|| letibot_tools::builtins::task::TaskStatus::Running {
        note: Some(waiting_where(open)),
        child: None,
    })
}

/// What a turn of a child that has just ended settles the parent's slot with.
///
/// `news` is what the turn said ([`later_news`]); `spoke` is somebody's word rather than the
/// harness's own clock; `open` is what the child still holds, read AFTER the turn; `waited` is the
/// answer it gave over a job, read BEFORE it. Two corrections, and they are one defect from its two
/// sides: a child that still holds a job has not finished, whatever its turn said - and a child
/// whose wait this turn ENDED has finished, even when the turn said no words at all, because the
/// turn a job's ending wakes is where the answer goes.
pub fn turn_end_news(
    news: Option<letibot_tools::builtins::task::TaskStatus>,
    spoke: bool,
    open: &[String],
    waited: Option<&str>,
) -> Option<letibot_tools::builtins::task::TaskStatus> {
    use letibot_tools::builtins::task::TaskStatus;
    let said = match &news {
        Some(TaskStatus::Done { answer, .. }) if !answer.trim().is_empty() => Some(answer.clone()),
        _ => None,
    };
    if let (Some(waited), true) = (waited, spoke) {
        if !open.is_empty() {
            return waiting_on_jobs(open);
        }
        return Some(TaskStatus::Done {
            answer: said.unwrap_or_else(|| waited.to_string()),
            child: None,
        });
    }
    match &news {
        Some(TaskStatus::Done { .. }) if !open.is_empty() => waiting_on_jobs(open),
        _ => news,
    }
}

/// The newest thing the child said, which is its answer after a hold or a turn-back: an empty row
/// is a turn that only called tools, and it is not a newer answer than the one before it.
pub fn newest_answer(sub: &Harness) -> Option<String> {
    sub.items().iter().rev().find_map(|i| match i {
        TranscriptItem::Assistant { text, .. } if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    })
}

/// A child that ended its turn over jobs it started is turned back AT ONCE, at every placement:
/// the turn is [`jobs_open_notice`], and the child answers again once it has waited on them or
/// killed them. `reply`'s text becomes that newer answer, which is the one that goes up.
/// `running` is where the open jobs are read from - the session's own process host in production,
/// and a planted list in a test, which is the only way the schedule can be driven without one.
pub fn turned_back_for_its_jobs(
    sub: &mut Harness,
    turns: &mut ChildTurns,
    title: &str,
    reply: &mut Reply,
    running: &dyn Fn(&Harness) -> Vec<letibot_tools::exec::JobView>,
    publish: &dyn Fn(&str, &str),
) {
    let mut left = JOBS_TURN_BACKS;
    let mut told: Option<String> = None;
    loop {
        let jobs = running(sub);
        let seat = sub.seat();
        let Some(notice) = turn_back_for_jobs(&jobs, &mut left, &mut told, seat) else {
            break;
        };
        let list = open_jobs_clause(&jobs).unwrap_or_default();
        publish(
            "running",
            &format!("{title} — answered, and turned back for the job(s) it started: {list}"),
        );
        let out = crate::turn_tail::run_turn(sub, turns, crate::turn_tail::Door::Jobs, |h| {
            h.jobs_open_turn(&notice, &jobs)
        });
        if let Some(Ok(newer)) = out
            && !newer.text.trim().is_empty()
        {
            reply.text = newer.text;
        }
    }
}

/// [`serve_child`] with the clock handed in - the tests' door, and the only difference between
/// a child this daemon parks and one a test parks: the WINDOW is injected so the schedule can
/// be driven without sleeping through `TODO_NAG_AFTER`, and nothing else varies.
pub fn serve_child_under(
    sub: &mut Harness,
    hub: &Hub,
    sub_id: &str,
    nag: crate::sessions::TodoNagClock,
) -> ChildExit {
    let mut turns = ChildTurns::new(sub, sub_id, nag);
    serve_child_with(sub, hub, sub_id, &mut turns, None)
}

/// A subagent's own half of the shared turn tail: the `TurnOwner` for a session served on its own
/// thread, holding the clocks that thread keeps. What a child's second copy of that sequence was missing
/// is what this supplies: its title, a monitor waiter, the abandoned-call sweep and the failure's reason.
pub struct ChildTurns {
    registry: Arc<letibot_sessionlog::registry::Registry>,
    id: String,
    /// The idle plan-check - the same [`crate::sessions::TodoNagClock`] the daemon keeps for its
    /// own sessions, kept here because this thread is the only one that may drive the harness.
    nag: crate::sessions::TodoNagClock,
    /// The board's version is how this loop sees a write that ran no turn: a parent's `todo_write
    /// target=` moves the board from the parent's thread and wakes this reader, and only one of that and
    /// a wake that found nothing should re-arm the clock.
    board_version: u64,
    /// When this child's abandoned-call sweep is due - the child's own copy of the daemon's
    /// `sweep_at`, armed by every turn and run on this thread when it comes due.
    sweep_at: Option<std::time::Instant>,
    /// Whether this child's monitor waiter is running - one per session, `Sessions::armed`'s
    /// rule.
    wake_armed: bool,
    /// The child's row in the store, which every turn AFTER its first moves back to `running` for its
    /// length, so a restart in the middle of a parent's message turn resumes the child instead of reading
    /// its first answer as its state. `None` for a child with no record.
    record: Option<crate::subagent_record::SubagentRecord>,
    /// The parent's slot for THIS child. A later turn settles it again and hands the settlement
    /// up, because the slot was the whole of what a parent was told: it settled once, at the task
    /// answer, and every turn after it ended in silence.
    slot: Option<Arc<TaskSlot>>,
}

impl ChildTurns {
    pub fn new(sub: &Harness, sub_id: &str, nag: crate::sessions::TodoNagClock) -> ChildTurns {
        ChildTurns {
            registry: sub.session_registry.clone(),
            id: sub_id.to_string(),
            nag,
            // Read BEFORE the rows it describes, and that order is load-bearing: a parent's write landing
            // between the two orders fails differently. Rows-then-version would arm from the old rows and
            // find the version already moved, losing the nag for good; the version is the wider read.
            board_version: sub.todo_board_version(),
            sweep_at: None,
            wake_armed: false,
            record: None,
            slot: None,
        }
    }

    /// The slot the parent's runner holds for this child - see the field.
    fn with_slot(mut self, slot: &Arc<TaskSlot>) -> Self {
        self.slot = Some(slot.clone());
        self
    }

    /// The child's record, for its later turns to move - see the field.
    fn with_record(mut self, record: Option<crate::subagent_record::SubagentRecord>) -> Self {
        self.record = record;
        self
    }

    /// Re-arm the idle plan-check from NOW, when a turn ran or the board moved: the same two anchors
    /// `Sessions` has, since a parent's `todo_write target=` bumps the version here. The children and the
    /// jobs are taken fresh, and the operator's pause is read on every call so it can never be older.
    fn rearm(&mut self, sub: &Harness, turned: bool) {
        let v = sub.todo_board_version();
        let moved = v != self.board_version;
        self.board_version = v;
        self.nag.hold(sub.nag_hold());
        // The queue's census too, read the same way and for the same reason - and empty for a
        // child, because a child is not the project of its repository (`Harness::stuck_census`),
        // so a subagent's clock speaks about its plan and nothing else.
        self.nag.queue(sub.queue_news());
        if turned || moved {
            let rows = sub.todo_list();
            let jobs = sub.running_jobs(&rows);
            self.nag.rearm(
                &rows,
                std::time::Instant::now(),
                &sub.child_sessions(),
                &jobs,
            );
        }
    }
}

impl crate::turn_tail::TurnOwner for ChildTurns {
    fn arm_sweep(&mut self) {
        let at = std::time::Instant::now() + crate::sessions::SWEEP_AFTER;
        self.sweep_at = Some(self.sweep_at.map_or(at, |prev| prev.min(at)));
    }

    /// The parent or a head has spoken: the check is earned back  -
    /// `Sessions::note_operator_prompt`'s rule, for the session whose operator is whoever
    /// prompts it.
    fn spoken_to(&mut self, _h: &mut Harness) {
        self.nag.prompt_arrived();
    }

    fn title(&mut self, _h: &mut Harness, title: String) {
        self.registry.set_title(&self.id, title);
    }

    fn arm_wake(&mut self, h: &mut Harness) {
        if self.wake_armed {
            return;
        }
        match crate::turn_tail::spawn_monitor_wake(
            &self.registry,
            h,
            &self.id,
            std::time::Duration::from_secs(5),
        ) {
            Ok(armed) => self.wake_armed = armed,
            Err(e) => {
                h.hub().warn(
                    "monitor_wake_not_armed",
                    format!(
                        "this session's monitors will be POLLED, not woken: the waiter thread \
                         could not be started ({e})."
                    ),
                );
            }
        }
    }

    fn turn_ended(&mut self, h: &mut Harness, door: &crate::turn_tail::Door) {
        // A layer's notice is a transcript row and this thread is the child's only writer: the daemon's
        // plugin tick holds no harness for a child, so a trap a guard reported is handed over here.
        if let Some(host) = h.plugin_host() {
            for notice in host.take_notices() {
                if let Err(e) = h.note_to_model(&notice) {
                    eprintln!("  {} · a plugin notice could not be written: {e}", self.id);
                }
            }
        }
        // Said even when the turn failed - the metronome rule: a check the model never
        // answered must not come back every window, it is the same notice and the plan has not
        // moved. Recorded BEFORE the re-arm, which reads it.
        match door {
            crate::turn_tail::Door::Nag(notice) => {
                self.nag.queue(h.queue_news());
                self.nag.said(notice.clone(), std::time::Instant::now())
            }
            // A child is never told a census (`Harness::stuck_census` answers `None` for anything
            // but the project's root), so this arm exists for the clock's sake and not the
            // child's: the door is in the tail's vocabulary and the owner answers every door.
            crate::turn_tail::Door::Census => {
                self.nag.queue(h.queue_news());
                self.nag.census_said(std::time::Instant::now())
            }
            _ => {}
        }
        self.rearm(h, true);
        // After the re-arm, which arms the ladder's own deadline: an interval a `nag_` layer asked
        // for is the one that stands for a delivered check. Clamped here, where the bounds live.
        if matches!(door, crate::turn_tail::Door::Nag(_))
            && let Some(next) = h.nag_next()
        {
            self.nag.arm_in(
                crate::sessions::the_next_check(next, self.nag.timings()),
                std::time::Instant::now(),
            );
        }
    }
}

/// [`serve_child`]'s loop, with the owner's state - built by the caller so a child's FIRST turn
/// (its task, run in `run_to_completion`) goes through the same owner as every later one.
pub(crate) fn serve_child_with(
    sub: &mut Harness,
    hub: &Hub,
    sub_id: &str,
    turns: &mut ChildTurns,
    hold: Option<ChildHold>,
) -> ChildExit {
    use crate::turn_tail::Door;
    use letibot_sessionlog::hub::OwnWork;
    // The park clock (the idle-child policy, `Config::child_park_after`): restarted by
    // every piece of work this loop takes, so it measures idleness and not age. `None` is the
    // old loop - a child that waits for its hub to close, however long that is.
    let park_after = sub.config().child_park_after;
    let mut park_at = park_after.map(|d| std::time::Instant::now() + d);
    // The first turn just ended on this thread, so the clock starts from its end: the same arm the daemon
    // makes for a session it holds. A child that finished with an unfinished plan is exactly a session
    // whose last turn left work open.
    turns.rearm(sub, true);
    loop {
        // Holding its answer for what is still under it (a child with live children
        // is not done, nor one with a job in a VM that dies with its turn): back to the
        // caller the moment nothing is left, which is when its newest answer is the one to give.
        if hold.is_some_and(|h| h.over(sub, hub)) {
            return ChildExit::Settled;
        }
        // A stop that landed during the task turn was spent as that turn's interrupt, so no
        // `Stop` will reach this queue: the slot's mark is the stop, and a hold must not outlive it.
        if hold.is_some() && turns.slot.as_ref().is_some_and(|s| s.was_killed()) {
            // Whatever stopped THIS child stopped its children too: the same cause, not a second act.
            let by = turns
                .slot
                .as_ref()
                .map(|s| s.stop_cause())
                .unwrap_or(StopBy::Parent);
            sub.stop_children(by);
            return ChildExit::Stopped;
        }
        let deadline = [
            turns.nag.due_at(),
            park_at,
            turns.sweep_at,
            sub.limit_due_at(),
        ]
        .into_iter()
        .flatten()
        .min();
        let work = hub.take_own_work_until(deadline);
        let now_after = std::time::Instant::now();
        // The sweep, on the thread that owns the harness - `Sessions::sweep_abandoned_calls`
        // for a session the daemon holds, here for a child, which the daemon's sweep never
        // reached. It is not activity: nothing was asked of the child.
        if matches!(work, OwnWork::TimedOut) && turns.sweep_at.is_some_and(|at| at <= now_after) {
            turns.sweep_at = None;
            sub.sweep_abandoned_calls();
            continue;
        }
        // The provider's own clock, on the one thread that may drive this harness - the check the
        // daemon's idle pass makes for a session it holds (`Sessions::resume_due_limits`). A turn
        // ran or a switch was made, so the park clock starts over and every deadline is re-read.
        if matches!(work, OwnWork::TimedOut) && sub.limit_due() {
            let taken = sub.resume_due_limits_with(|h, notice| {
                later_turn(h, turns, Door::Limit, |h| {
                    h.resume_after_limit(notice).map(Some)
                })
            });
            if taken > 0 {
                park_at = park_after.map(|d| std::time::Instant::now() + d);
            }
            continue;
        }
        // Is this the park clock's deadline, and may the child go? Only when nothing else is
        // due: a plan-check that is armed is work outstanding, and a child with one is not idle.
        if matches!(work, OwnWork::TimedOut)
            && turns.nag.due_at().is_none_or(|d| d > now_after)
            && let (Some(at), Some(window)) = (park_at, park_after)
            && at <= now_after
        {
            // Nothing armed, the window spent: park unless the harness or a watching head still uses the
            // session. A jobs hold never parks: parking closes the VM, and a job that just exited is still
            // owed the turn that says so.
            if turns.nag.due_at().is_none()
                && hub.attached_heads() == 0
                && sub.park_refusal().is_none()
                && !matches!(hold, Some(ChildHold::Jobs | ChildHold::Limit))
            {
                return ChildExit::Parked;
            }
            park_at = Some(now_after + window);
            continue;
        }
        // Anything else is activity, and the park clock starts over from it.
        park_at = park_after.map(|d| std::time::Instant::now() + d);
        // `asking` is who sent it and which of their requests it answers: the mode door needs
        // both, because a confirmation is correlated by the asking head's own request id and a
        // refusal belongs to that head alone.
        let (kind, identity, voice, asking) = match work {
            // The hub closed: the daemon is going away, or this session was reaped.
            OwnWork::Closed => return ChildExit::Closed,
            // A wake has no command behind it and needs none: its content is *something this session owns
            // has settled*, and the settlement is in its own queue. `wake` takes it and runs the turn, or
            // finds it taken at a round boundary and runs nothing, so one settlement is not delivered twice.
            OwnWork::Wake => {
                // A wake that ran nothing re-arms nothing, the same answer the worker's `wake` gives. A
                // board that MOVED under the wake does re-arm, which is the parent's write arriving.
                if later_turn(sub, turns, Door::Wake, |h| h.wake()).is_none() {
                    turns.rearm(sub, false);
                }
                continue;
            }
            // The idle plan-check, delivered on the thread that owns the harness, because the worker holds
            // no harness for this session. Disarmed before the turn as `due_now` does for the worker, since a
            // delivery that left the old deadline would fire again at once.
            OwnWork::TimedOut => {
                turns.nag.fired();
                // A paused child's deadline is the pause's end, not a check: the pause is lifted and said,
                // the clock re-armed, and no turn runs.
                if let Some(p) = sub.nag_pause() {
                    if p.over_at(letibot_sessionlog::registry::now_ms()) {
                        let _ = sub.resume_nags(crate::nag_pause::Resumed::AtItsEnd);
                    }
                    turns.rearm(sub, true);
                    continue;
                }
                // Recorded as the clock reads the plan, not as the wording sent (`nag_said_as`).
                let notice = sub.nag_said_as();
                // The clock's own numbers, written before the turn, so a `nag_` layer decides on
                // the same facts this child's clock does.
                sub.nag_readings(turns.nag.readings(std::time::Instant::now()));
                if later_turn(sub, turns, Door::Nag(notice.clone()), |h| h.nag_turn()).is_none() {
                    // R742: the check may have been SAID FOR THE RECORD - it named no act, so no turn
                    // ran and the tail that records a delivery never did. The clock still has to learn
                    // it was said, or a parked plan comes due again and a re-asked wait stays in its
                    // window: `said` here, then the re-arm the tail would have done - on the delivery,
                    // which is what `turned` means to `rearm` from this door.
                    let for_the_record = sub.take_nag_for_the_record();
                    if for_the_record {
                        turns.nag.said(notice, std::time::Instant::now());
                    }
                    turns.rearm(sub, for_the_record);
                    // A check the layer held back still owes the clock an arming - at the interval
                    // it asked for, clamped to the config's bounds.
                    if let Some(next) = sub.nag_next() {
                        turns.nag.arm_in(
                            crate::sessions::the_next_check(next, turns.nag.timings()),
                            std::time::Instant::now(),
                        );
                    }
                }
                continue;
            }
            OwnWork::Command(cmd) => {
                let voice = Voice::of_command(&cmd, Some(hub));
                (
                    cmd.kind,
                    cmd.identity,
                    voice,
                    (cmd.head_id, cmd.client_request_id),
                )
            }
        };
        match child_command(&kind, &voice) {
            // The same door the first prompt took: a child is a session, and a prompt to it is a turn
            // through the shared tail like any other. The operator's answer to a row's question arrives here
            // too, on the thread that owns this board.
            ChildCommand::AnswerTodo => {
                let letibot_sessionlog::CommandKind::AnswerTodo {
                    content,
                    question,
                    answer,
                } = &kind
                else {
                    unreachable!("`child_command` answers a todo for AnswerTodo and nothing else");
                };
                match sub.answer_operator_ask(content, question, answer) {
                    Ok(line) => {
                        later_turn(sub, turns, Door::Prompt, |h| {
                            h.submit_voiced(&voice, &line, Vec::new(), Vec::new())
                                .map(Some)
                        });
                    }
                    Err(why) => {
                        hub.warn(
                            "todo_answer_refused",
                            format!("your answer on `{}` was not taken: {why}", content.trim()),
                        );
                        turns.rearm(sub, false);
                    }
                }
            }
            ChildCommand::Answer => {
                let (text, attachments, context) = match &kind {
                    letibot_sessionlog::CommandKind::Prompt {
                        text,
                        attachments,
                        context,
                        ..
                    } => (text.clone(), attachments.clone(), context.clone()),
                    _ => unreachable!("`child_command` answers a Prompt and nothing else"),
                };
                let door = if voice.is_operator() {
                    Door::Prompt
                } else {
                    Door::Message
                };
                later_turn(sub, turns, door, |h| {
                    h.submit_with_context_from(
                        &text,
                        &attachments,
                        context.as_ref(),
                        &voice,
                        Vec::new(),
                    )
                    .map(Some)
                });
            }
            // A parent's message with no turn to steer it into, so one is started. The words are recorded as
            // the parent's, naming which, so they can neither authorise nor be read as the operator's; the
            // mid-turn door speaks the same text, so a session cannot tell which state it was in.
            ChildCommand::Hear => {
                let (from, text, intent) = match &kind {
                    letibot_sessionlog::CommandKind::Message { from, text, intent } => {
                        (from.clone(), text.clone(), *intent)
                    }
                    _ => unreachable!("`child_command` hears a Message and nothing else"),
                };
                later_turn(sub, turns, Door::Message, |h| {
                    h.parents_message_turn(&from, &text, Vec::new(), intent)
                        .map(Some)
                });
            }
            // The children first, then this session: stopping is a tree's downward edge, and this is where a
            // child between turns receives it. It then leaves, because an interrupt that reaches a session
            // stops it, and a stopped session that stayed would be the shape this change is against.
            ChildCommand::Stop => {
                // The interrupt reached THIS child, so its own children go with it - and on the cause
                // the interrupt CARRIED, which is the door's own word for this whole subtree. It is
                // not read off the slot: `kill_by` marks the slot only once the daemon said yes, so a
                // child that took the stop first would claim a parent's act, and a reopened child has
                // no slot at all - a two-level subtree then ended `parent` and nothing under it could
                // be resumed, which is the incident this cause exists for.
                let by = match &kind {
                    letibot_sessionlog::CommandKind::Interrupt { by, .. } => {
                        crate::stop_cause::into_stop_by(by.clone())
                    }
                    _ => unreachable!("`child_command` stops on an Interrupt and nothing else"),
                };
                sub.stop_children(by);
                return ChildExit::Stopped;
            }
            // A clear is not a turn, so nothing runs after it: the fork lands, the row says so, and the child
            // waits for its next word as it was. The same two publications the daemon's arm makes, so a head
            // attached to a child reads the same boundary it reads on a root.
            ChildCommand::Clear => {
                let next = match &kind {
                    letibot_sessionlog::CommandKind::Slash { line } => {
                        match crate::slash::Slash::parse(line) {
                            crate::slash::Slash::Clear { next } => next,
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let (code, detail) = match sub.clear_conversation(next.as_deref()) {
                    Ok(r) => {
                        sub.publish_cleared(&r);
                        ("slash", format!("/clear\n{}", clear_reply(&r)))
                    }
                    Err(e) => ("slash_refused", format!("/clear\n{e}")),
                };
                hub.warn(code, detail);
                // No turn ran and the board did not move - `Leave`'s reading of the clock.
                turns.rearm(sub, false);
            }
            // `/nag` on this child, answered here and published as the worker publishes every
            // verb's reply (`slash` / `slash_refused`, the line echoed first), then the clock
            // re-armed with whatever the verb left - the pause's end, or the plan's own check.
            ChildCommand::Nag => {
                let line = match &kind {
                    letibot_sessionlog::CommandKind::Slash { line } => line.clone(),
                    _ => unreachable!("`child_command` answers `/nag` and nothing else"),
                };
                let reply = match crate::slash::Slash::parse(&line) {
                    crate::slash::Slash::Nag(verb) => sub.nag_verb(
                        verb,
                        crate::nag_pause::NagBy::from_identity(&identity, sub_id),
                    ),
                    _ => unreachable!("`child_command` matched this line as `/nag`"),
                };
                let (code, detail) = reply.warning(&line);
                hub.warn(code, detail);
                turns.rearm(sub, true);
            }
            // `/models` on this child: the model that answers IT, or the one its own subagents run
            // on. Both are the harness this thread owns and the session row it writes, so the verb
            // is answered here, in the same two publications the worker makes for a root.
            ChildCommand::Models => {
                let line = match &kind {
                    letibot_sessionlog::CommandKind::Slash { line } => line.clone(),
                    _ => unreachable!("`child_command` answers `/models` and nothing else"),
                };
                // A plain line here between turns is the SAME question the daemon's slash door asks
                // a root: the next turn of THIS conversation pays for a cold cache at the new door,
                // and the next fold asks a smaller question. Two lines are not questions: a parent's
                // own switch forwarded here (`tell_the_children`, `task_model`) is its instruction,
                // and any other program's line is one too - a card is put to a person, and a bridge's
                // `leticode_model` reads the same `/models` door a root does and would be asked itself
                // (R538). `NagBy` is the daemon's one reading of who sent a command.
                let from_a_person = crate::nag_pause::NagBy::from_identity(&identity, sub_id)
                    == crate::nag_pause::NagBy::Operator;
                let reply = if !from_a_person
                    || a_parents_models_line(&identity, sub.config().parent_session_id.as_deref())
                {
                    sub.apply_a_models_line(&line)
                } else {
                    match sub.ask_when_between_turns(&line, true) {
                        crate::harness::switch_ask::BetweenTurns::Plain => {
                            sub.apply_a_models_line(&line)
                        }
                        crate::harness::switch_ask::BetweenTurns::Asked(said) => {
                            crate::slash::SlashReply {
                                lines: vec![said],
                                ok: true,
                            }
                        }
                        crate::harness::switch_ask::BetweenTurns::Refused(why) => {
                            crate::slash::SlashReply {
                                lines: vec![why],
                                ok: false,
                            }
                        }
                    }
                };
                let (code, detail) = reply.warning(&line);
                hub.warn(code, detail);
                // A model switch is not a turn: the child's clock keeps its own anchor.
                turns.rearm(sub, true);
            }
            // `models cancel` at this child: the pending switch is this harness's field, so the word
            // is answered here. The same door the card's own cancel goes through, and the same
            // sentence the daemon's slash door says for a root.
            ChildCommand::ModelsCancel => {
                let line = match &kind {
                    letibot_sessionlog::CommandKind::Slash { line } => line.clone(),
                    _ => unreachable!("`child_command` answers `models cancel` and nothing else"),
                };
                let reply = match sub
                    .call_off_the_pending_switch("the status row's `cancel` was clicked")
                {
                    Some(said) => crate::slash::SlashReply {
                        lines: vec![said],
                        ok: true,
                    },
                    None => crate::slash::SlashReply {
                        lines: vec![
                            "no switch is waiting for its moment, so there is nothing to call off. \
                             `/models` lists the doors."
                                .into(),
                        ],
                        ok: false,
                    },
                };
                let (code, detail) = reply.warning(&line);
                hub.warn(code, detail);
                turns.rearm(sub, true);
            }
            // A seat's `leticode_mode` asked for THIS child's point. The two publications are the
            // daemon's own for this door (`Sessions::execute`), so a head attached to a child reads
            // the same frames it reads on a root: the card, the settle, and a refusal that names
            // the request it refuses and goes to the head that asked for it.
            ChildCommand::ModeAsk => {
                let letibot_sessionlog::CommandKind::ModeConfirm { name, seat } = &kind else {
                    unreachable!("`child_command` asks a mode for ModeConfirm and nothing else");
                };
                let (name, seat) = (name.clone(), seat.clone());
                let (head, request_id) = asking;
                if let Err(why) = sub.ask_mode_confirm(&name, &head, &identity, &request_id, &seat)
                {
                    hub.push_frame_to(
                        &head,
                        letibot_sessionlog::protocol::ServerFrame::Rejected {
                            client_request_id: request_id,
                            reason: why.clone(),
                            expected_seq: 0,
                            actual_seq: hub.head_seq(),
                        },
                    );
                    hub.warn("mode_confirm_refused", why);
                }
                // A card is not a turn; the answer arrives as its own command.
                turns.rearm(sub, false);
            }
            // The other side of that card. A child that can be asked must be answerable, or the
            // only thing a head could do with its confirmation is watch it.
            ChildCommand::ModeConsent => {
                let letibot_sessionlog::CommandKind::ModeConsent { req_id, yes } = &kind else {
                    unreachable!(
                        "`child_command` answers a consent for ModeConsent and nothing else"
                    );
                };
                let (req_id, yes) = (req_id.clone(), *yes);
                let (head, request_id) = asking;
                if let Err(why) = sub.answer_mode_confirm(&req_id, yes, &head, &identity) {
                    hub.push_frame_to(
                        &head,
                        letibot_sessionlog::protocol::ServerFrame::Rejected {
                            client_request_id: request_id,
                            reason: why.clone(),
                            expected_seq: 0,
                            actual_seq: hub.head_seq(),
                        },
                    );
                    hub.warn("mode_consent_refused", why);
                }
                turns.rearm(sub, false);
            }
            // The asker stopped waiting for the card above and takes its question back (R405): a
            // refusal on the child's own thread, the same one `Sessions::dispatch` runs for a root.
            ChildCommand::ModeWithdraw => {
                let letibot_sessionlog::CommandKind::ModeWithdraw { ask } = &kind else {
                    unreachable!(
                        "`child_command` takes back an ask for ModeWithdraw and nothing else"
                    );
                };
                let ask = ask.clone();
                let (head, request_id) = asking;
                if let Err(why) = sub.withdraw_mode_confirm(&ask, &head, &identity) {
                    hub.push_frame_to(
                        &head,
                        letibot_sessionlog::protocol::ServerFrame::Rejected {
                            client_request_id: request_id,
                            reason: why.clone(),
                            expected_seq: 0,
                            actual_seq: hub.head_seq(),
                        },
                    );
                    hub.warn("mode_withdraw_refused", why);
                }
                turns.rearm(sub, false);
            }
            // `/mode` typed in a head on this child's tab. The parent's ceiling is the move's own
            // check (`within_parent`), and the refusal names it — which is the same answer the
            // worker gives for this command taken mid-turn (`apply_queued_mode`).
            ChildCommand::ModeSet => {
                let letibot_sessionlog::CommandKind::Mode { name, consented } = &kind else {
                    unreachable!("`child_command` sets a mode for Mode and nothing else");
                };
                let (name, consented) = (name.clone(), *consented);
                match letibot_tools::mode::Mode::parse(&name) {
                    Ok(mode) => match sub.move_mode(mode, consented) {
                        Ok(said) => {
                            hub.warn("mode_set", format!("{said}. {}", sub.config().mode.summary))
                        }
                        Err(why) => hub.warn(
                            "mode_set_refused",
                            format!("this session stays at `{}`: {why}", sub.config().mode.name),
                        ),
                    },
                    Err(e) => hub.warn("mode_unknown", e),
                };
                turns.rearm(sub, false);
            }
            ChildCommand::Leave(why) => {
                // The console says WHAT THE HEAD IS TOLD, not a second sentence of its own: for a
                // consent refused for the voice it came from, the reason is not that the parent owns
                // the door, and a line claiming it would be read beside the warning.
                let said = child_leave_said(sub_id, &kind, why);
                eprintln!("  {said}");
                hub.warn("child_door_refused", said);
                // Nothing ran and nothing moved, so the clock keeps its own anchor.
                turns.rearm(sub, false);
            }
        }
    }
}

/// Whether this door is somebody's word and not the harness's own clock: a parent's prompt or
/// message, and the wake a settlement or a firing rings. A plan-check or the census is the
/// harness talking to itself, and a parent is not told about it.
pub(crate) fn somebody_spoke(door: &crate::turn_tail::Door) -> bool {
    use crate::turn_tail::Door;
    matches!(door, Door::Prompt | Door::Message | Door::Wake)
}

/// Whether the daemon that wrote a record is still up: another instance whose life row says so
///. The store is shared, so its records are not a stop's, and a second copy of its child
/// would be the double resume this exists to stop.
fn writer_running(store: &crate::subagent_record::RunStore, instance: &str) -> bool {
    let now = letibot_sessionlog::registry::now_ms();
    store
        .with(|s| Ok(crate::restart::is_running(s, instance, now)))
        .unwrap_or(false)
}

/// What a turn after the child's first settles its slot with, `None` when the turn is not news.
/// A turn before the slot settled is the hold's, part of the answer it ends with. A turn that
/// answered nothing is not news either: the slot already holds the child's last word.
pub(crate) fn later_news(
    somebody_spoke: bool,
    settled_before: bool,
    out: &Option<Result<Reply, HarnessError>>,
) -> Option<letibot_tools::builtins::task::TaskStatus> {
    let silent = settled_before && matches!(out, Some(Ok(reply)) if reply.text.trim().is_empty());
    if !somebody_spoke || !settled_before || silent {
        return None;
    }
    Some(match out.as_ref()? {
        Ok(reply) => letibot_tools::builtins::task::TaskStatus::Done {
            answer: reply.text.clone(),
            child: None,
        },
        Err(e) => letibot_tools::builtins::task::TaskStatus::Failed {
            why: said_failure(e),
        },
    })
}

/// What a later turn's answer does to the parent's slot. A child that had ANSWERED already is a
/// later settlement: the record keeps the first outcome (`settle_later`). A child that was WAITING
/// on a job answered for the first time here - the wait was not an answer, so the record moves with
/// this one and a restart reads the child as finished rather than as one to bring back.
pub(crate) fn slot_settled_by_a_later_turn(
    slot: &TaskSlot,
    status: letibot_tools::builtins::task::TaskStatus,
    was_waiting: bool,
) {
    match was_waiting {
        true => slot.settle(status),
        false => slot.settle_later(status),
    }
}

/// What a turn said, when it said anything at all: a reply of only whitespace is a turn that
/// called tools and added no words, and it is not a newer answer than the one before it.
pub(crate) fn words_of(out: &Option<Result<Reply, HarnessError>>) -> Option<String> {
    match out {
        Some(Ok(reply)) if !reply.text.trim().is_empty() => Some(reply.text.trim().to_string()),
        _ => None,
    }
}

/// The later turns that CERTAINLY run one: a prompt and a parent's message. A wake, a plan check
/// and a limit park may find nothing to say (`run_turn` answers `None` and no turn ran), so a
/// `running` row for one of those would be a row nothing takes back.
pub(crate) fn a_later_turn_runs(door: &crate::turn_tail::Door) -> bool {
    use crate::turn_tail::Door;
    matches!(door, Door::Prompt | Door::Message)
}

/// A turn of a child, said on its PARENT's hub: `running` while it is in flight, and the word it
/// ended with when it is over. The state word is what a head's count reads
/// (`SubagentState::is_finished`), so a child that is working has to say so or it is drawn as the
/// ending of the turn before it - which is what a woken child was.
///
/// The spawn says the first one (`run_to_completion`); every later turn comes through here, from
/// the door that runs it: the child's own thread ([`later_turn`]) or the daemon's worker, which is
/// where a PARKED child's message lands (`Sessions::turn_held`). Every field but the state is left
/// empty - a field an event does not carry is NOT SAID (`publish_stopping`'s own rule) - so a row
/// that already exists keeps the task, role, model and title the spawn gave it, and the name comes
/// from the registry rather than from a second derivation.
pub(crate) fn say_a_childs_turn(
    registry: &letibot_sessionlog::registry::Registry,
    parent: &str,
    child: &str,
    state: &str,
    said: &str,
    answer: Option<String>,
) {
    let Some(hub) = registry.get(parent) else {
        return;
    };
    hub.publish(SessionEvent::Subagent {
        subagent_id: child.to_string(),
        state: state.to_string(),
        prompt: said.to_string(),
        role: String::new(),
        task: String::new(),
        model: String::new(),
        answer,
        slug: registry.slug(child).unwrap_or_default(),
    });
}

/// The state word a child whose turn parked on a provider limit holds on its parent's wall: the
/// same word as the spawn's own park, so one door cannot say `running` and the other `failed`.
pub(crate) const LIMIT_PARK_STATE: &str = "running";

/// The clause a park is told under, on the parent's row. The spawn's own publish and a later
/// turn's ending share it, so what a parent reads about a parked child does not depend on which
/// turn parked.
pub(crate) const LIMIT_PARK_CLAUSE: &str = "parked on a provider limit, resumes on its own";

/// Whether a later turn ended by parking rather than answering or refusing. The door asks, because
/// the turn is not news either: no settlement is made and no slot is filled from it.
fn a_turn_parked_on_a_limit(out: &Option<Result<Reply, HarnessError>>) -> bool {
    matches!(out, Some(Err(HarnessError::LimitParked { .. })))
}

/// What a later turn of a child ended with, off the three facts that decide it - what the turn
/// returned, what the child still holds, and whether a stop reached it. `None` is a door that ran
/// no turn, which has no ending either. `held` is the word the spawn's own path uses for a child
/// that has not answered because work it started is still running; `failed` is the turn's own
/// refusal, and what a stopped turn is (a stop is not an answer, whatever text the interrupt
/// handed back); `LIMIT_PARK_STATE` is a turn the provider's clock took, which is not a refusal
/// either; and `done` is a turn that spoke, with its words kept beside the row's state.
pub(crate) fn a_later_turns_ending(
    out: &Option<Result<Reply, HarnessError>>,
    open: &[String],
    killed: bool,
) -> Option<(&'static str, String, Option<String>)> {
    if killed {
        return out
            .is_some()
            .then(|| ("failed", STOPPED_NOT_AN_ANSWER.to_string(), None));
    }
    match out {
        None => None,
        // A park is not a refusal: the same turn runs again at the reset, and its answer is the
        // news then. `failed` would take the child off the wall while its clock is still running.
        Some(Err(HarnessError::LimitParked { said })) => Some((
            LIMIT_PARK_STATE,
            format!("{LIMIT_PARK_CLAUSE}: {said}"),
            None,
        )),
        Some(Err(e)) => Some(("failed", said_failure(e), None)),
        Some(Ok(_)) if !open.is_empty() => Some(("held", waiting_where(open), None)),
        Some(Ok(reply)) => match reply.text.trim() {
            // A turn that only called tools says nothing about the words on the row, and its
            // ending is still said: the row may not stay `running`.
            "" => Some(("done", String::new(), None)),
            text => Some((
                "done",
                crate::jobwatch::first_line(text),
                Some(text.to_string()),
            )),
        },
    }
}

/// The ending of a turn a child has just run, said on its PARENT's hub. Both doors that run a
/// child's later turn go through here: [`later_turn`] on the child's own thread, and
/// [`a_child_turn_ended`] on the worker, where a parked child's turn lands.
///
/// A turn that RAN says its ending, whatever the door announced going in. `a_later_turns_ending`
/// answers `None` for a door that ran nothing, so this cannot leave a row on a word nothing takes
/// back - and a row left on the word of the turn BEFORE this one is read as work still running.
///
/// `slot` is the parent's slot for this child where the door holds one: a terminal word CLOSES an
/// open `stopping` row (`TaskSlot::an_ending_has_been_said`), the row the child's thread asks about
/// at its exit. `TaskSlot::claim_ending` answers a different question, a child that never opened.
pub(crate) fn say_a_later_turns_ending(
    registry: &letibot_sessionlog::registry::Registry,
    parent: &str,
    child: &str,
    slot: Option<&TaskSlot>,
    out: &Option<Result<Reply, HarnessError>>,
    open: &[String],
) {
    let killed = slot.is_some_and(|s| s.was_killed());
    let Some((state, said, answer)) = a_later_turns_ending(out, open, killed) else {
        return;
    };
    if matches!(state, "done" | "failed")
        && let Some(slot) = slot
    {
        slot.an_ending_has_been_said();
    }
    say_a_childs_turn(registry, parent, child, state, &said, answer);
}

/// The ending a STOP gives a child whose turn was parked on a provider limit. There is no turn to
/// end - a park leaves the turn owed and settles nothing - so no `a_child_turn_ended` reaches this
/// child, and the row its parent counts by keeps the park's `running` (or the `stopping` a
/// `job_kill` published over it) for the rest of the daemon's life. The stop's own sentence ends it.
///
/// `trees` is the PARENT's tree: this is called from the daemon's worker, which holds the child's
/// harness and not its slot.
pub(crate) fn a_parked_childs_turn_ended(
    registry: &letibot_sessionlog::registry::Registry,
    trees: &super::trees::Trees,
    parent: &str,
    child: &str,
    said: &str,
) {
    // The slot may be gone (a child this daemon has no place for); the ROW is the parent's and is
    // still worth saying, because a head draws it from the hub and not from the slot.
    if let Some(slot) = trees.of(parent).and_then(|t| t.slot(child)) {
        slot.an_ending_has_been_said();
    }
    say_a_childs_turn(registry, parent, child, "failed", said, None);
}

/// A turn of a child after its first: `run_turn`, with the child's record moved to `running` for its
/// length and put back when it ends, or left running when it ended because the daemon is stopping.
/// Its answer settles the parent's slot again too - see [`ChildTurns::slot`].
///
/// Public for the reason [`serve_child_under`] is: a child's thread's doors are driven from outside
/// this module, and the row this turn leaves on its parent's hub is the fact a head counts by.
pub fn later_turn(
    sub: &mut Harness,
    turns: &mut ChildTurns,
    door: crate::turn_tail::Door,
    turn: impl FnOnce(&mut Harness) -> Result<Option<Reply>, HarnessError>,
) -> Option<Result<Reply, HarnessError>> {
    let record = turns.record.clone();
    let prior = record.as_ref().and_then(|r| r.later_turn_began());
    let somebody_spoke = somebody_spoke(&door);
    // The row this turn is owed, and the half a head counts by: `running` from before the turn to
    // after it, whatever the ending is. The spawn published the first one; from the second turn on,
    // nothing did, so a woken child was drawn as the ending of the turn before it.
    let parent = sub.config().parent_session_id.clone();
    // Whether this turn says itself on the parent's hub at all: read before the door is moved into
    // `run_turn`, and used at both ends.
    let announces = a_later_turn_runs(&door);
    if announces && let Some(parent) = parent.as_deref() {
        say_a_childs_turn(
            &sub.session_registry,
            parent,
            &turns.id,
            "running",
            "",
            None,
        );
    }
    // Whether the parent is owed this turn's word. A turn before the slot settled is part of the
    // answer the slot is waiting for, not news of its own - but a WAITING child's slot is *running*
    // and its answer is still owed, so the turn a job's ending wakes is news (see `turn_end_news`).
    let settled_before = turns
        .slot
        .as_ref()
        .is_some_and(|s| s.news_is_a_later_turn());
    // The last word it gave over the job it was waiting on, read BEFORE the turn: the turn about to
    // run may end the wait, and the sentence it was blocked by is then gone. `Some` here is also the
    // fact that this turn's answer is the child's FIRST - the wait was not one, so the record moves
    // on this settlement and there is no earlier answer for it to go beside.
    let waited = turns.slot.as_ref().and_then(|s| s.waiting_answer());
    let was_waiting = waited.is_some();
    let out = crate::turn_tail::run_turn(sub, turns, door, turn);
    if let (Some(r), Some(prior)) = (&record, &prior) {
        r.later_turn_ended(prior);
    }
    // Read AFTER the turn: what it still holds is what decides whether it has finished.
    let open = sub.open_processes();
    // And the same word the answer's door gives below: a turn that ends over a job leaves this
    // session parked on it, so each ending is the wake that turn is for, not a batched notice.
    if let Some(w) = sub.job_watchers() {
        w.ended_turn_over(&open);
    }
    // The ending of the turn this door ran, said whatever the door was. Gating it on `announces`
    // is what left a child that answered its own wake reading `held` to its parent for good: the
    // announce is the `running` row the turn may earn going in, the ending is owed by the turn.
    if let Some(parent) = parent.as_deref() {
        say_a_later_turns_ending(
            &sub.session_registry,
            parent,
            &turns.id,
            turns.slot.as_deref(),
            &out,
            &open,
        );
    }
    // A park is not this turn's news. The same turn runs again when the provider's limit lifts and
    // its answer is the settlement THEN, so nothing is told to the parent and the slot keeps what
    // it holds: `failed` over a child that had already answered would be a verdict on a turn that
    // has not been taken yet.
    if !a_turn_parked_on_a_limit(&out)
        && let Some(slot) = &turns.slot
        && let Some(status) = turn_end_news(
            later_news(somebody_spoke, settled_before, &out),
            somebody_spoke,
            &open,
            waited.as_deref(),
        )
    {
        // Still waiting: the slot is told (a new job of its own, or the same one), and the parent is
        // not - it was told once, and a second *still running* is news it already has.
        if let letibot_tools::builtins::task::TaskStatus::Running { note, .. } = &status {
            slot.wait_again(
                note.clone().unwrap_or_else(|| waiting_where(&open)),
                words_of(&out),
            );
            return out;
        }
        let (state, answer) = match &status {
            letibot_tools::builtins::task::TaskStatus::Failed { why } => ("failed", why.clone()),
            other => (
                "done",
                match other {
                    letibot_tools::builtins::task::TaskStatus::Done { answer, .. } => {
                        answer.clone()
                    }
                    _ => String::new(),
                },
            ),
        };
        let detail = crate::jobwatch::first_line(&answer);
        slot_settled_by_a_later_turn(slot, status, was_waiting);
        // This turn's answer is the child's last word, kept where `collect` reads it: a later
        // turn's reply is what `task_result` answers with, not the first one it gave. NOT for a
        // child that was waiting: this is its FIRST answer, so nothing goes beside an earlier one.
        let again = match &out {
            Some(Ok(reply)) if settled_before && !was_waiting => {
                slot.spoke_again(reply.text.trim());
                true
            }
            _ => false,
        };
        if let (Some(watch), Some(owner)) =
            (sub.job_watchers(), sub.config().parent_session_id.clone())
        {
            watch.settle_up(crate::jobwatch::JobCompletion {
                memory: None,
                kind: crate::jobwatch::BackgroundKind::Subagent,
                owner,
                job: turns.id.clone(),
                command: String::new(),
                slug: slot.slug.clone(),
                state: state.to_string(),
                produced: 0,
                elapsed_ms: 0,
                detail,
                answer,
                arrived: std::time::SystemTime::now(),
                later: again,
            });
        }
    }
    out
}

/// A later turn of a child the daemon's worker ran: a parked child has no thread, so the parent's side makes the two acts its thread would make in [`later_turn`].
/// Without them `task_result` keeps answering the first answer. `settled_before` is read before the turn,
/// and `open` is what the child holds, read after it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn a_child_turn_ended(
    registry: &letibot_sessionlog::registry::Registry,
    trees: &super::trees::Trees,
    parent: &str,
    child: &str,
    somebody_spoke: bool,
    settled_before: bool,
    open: &[String],
    out: &Option<Result<Reply, HarnessError>>,
) {
    let Some(tree) = trees.of(parent) else {
        return;
    };
    let Some(slot) = tree.slot(child) else {
        return;
    };
    // The same word the child's own thread gives at its turn's end. This is the door the daemon's
    // worker runs a parked child's later turns through, so without it a restart would leave that
    // child's endings to the cap: the child's OWN tree, not the parent's.
    if let Some(own) = trees.of(child) {
        own.watch.ended_turn_over(open);
    }
    // The turn's own word, through the same door the child's thread uses. Its guard is the slot
    // above: this turn belongs to a slot in the parent's tree, so a row is never left hanging.
    say_a_later_turns_ending(registry, parent, child, Some(&slot), out, open);
    // The same rule as the child's thread's door: a park leaves the turn owed, so it settles
    // nothing and tells the parent nothing beyond the row the door above just said.
    if a_turn_parked_on_a_limit(out) {
        return;
    }
    // Read BEFORE the settlement and after the turn: `Some` is the fact that this turn's answer is
    // the child's FIRST, because the wait it was on was not an answer at all.
    let was_waiting = slot.waiting_on_a_job();
    let Some(status) = turn_end_news(
        later_news(somebody_spoke, settled_before, out),
        somebody_spoke,
        open,
        slot.waiting_answer().as_deref(),
    ) else {
        return;
    };
    // Still waiting for a job: the slot is told, and the parent is not - it already has that.
    if let letibot_tools::builtins::task::TaskStatus::Running { note, .. } = &status {
        slot.wait_again(
            note.clone().unwrap_or_else(|| waiting_where(open)),
            words_of(out),
        );
        return;
    }
    let (state, answer) = match &status {
        letibot_tools::builtins::task::TaskStatus::Failed { why } => ("failed", why.clone()),
        other => (
            "done",
            match other {
                letibot_tools::builtins::task::TaskStatus::Done { answer, .. } => answer.clone(),
                _ => String::new(),
            },
        ),
    };
    let detail = crate::jobwatch::first_line(&answer);
    slot_settled_by_a_later_turn(&slot, status, was_waiting);
    // This turn's answer is the child's last word, kept where `collect` reads it - unless it is the
    // child's FIRST word, which is the slot's settled answer already.
    let again = match out {
        Some(Ok(reply)) if !reply.text.trim().is_empty() && !was_waiting => {
            slot.spoke_again(reply.text.trim());
            true
        }
        _ => false,
    };
    tree.watch.settle_here(crate::jobwatch::JobCompletion {
        memory: None,
        kind: crate::jobwatch::BackgroundKind::Subagent,
        owner: parent.to_string(),
        job: child.to_string(),
        command: String::new(),
        slug: slot.name(),
        state: state.to_string(),
        produced: 0,
        elapsed_ms: 0,
        detail,
        answer,
        arrived: std::time::SystemTime::now(),
        later: again,
    });
}

/// A failed child's ending, in the only order that leaves nothing running in a removed tree: its
/// worktree goes first, then its survivors are handed to the parent. A handed-over process keeps the
/// directory it stands in, so the reverse order leaves it writing into a path nothing owns.
pub(crate) fn a_failed_childs_ending(
    reap: impl FnOnce() -> Result<(), String>,
    settle: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let _ = reap();
    settle()
}

/// The session's children, and the whole of the supervision edge between them. A parent owns its
/// children's lifecycle, an exit goes parent-ward and never to the root, termination walks the subtree
/// downward one level per session, and depth is a bound refused by name rather than a prohibition.
#[derive(Clone)]
pub(crate) struct HarnessTaskRunner {
    /// The shared pieces, held as `Arc` so the runner is `'static` while the parent
    /// harness still borrows them. Reassembled into a temporary [`Parts`] inside
    /// [`HarnessTaskRunner::run`] for the sub harness to borrow.
    pub(crate) vocab: Arc<Vocab>,
    pub(crate) wiring: Arc<Wiring>,
    pub(crate) mode_store: Arc<std::sync::RwLock<crate::modes::ModeStore>>,
    /// The daemon's session registry, so a subagent is a real session an operator
    /// can see and attach rather than a turn hidden inside the parent's.
    pub(crate) registry: Arc<letibot_sessionlog::registry::Registry>,
    /// This session as heir of its children's estates: the process host a child's survivor is handed to.
    /// A slot because the runner is built before the backend host exists. Carries the watchers too ([`letibot_tools::exec::ProcessHost::monitors`]).
    pub(crate) heir: Arc<std::sync::Mutex<Option<Arc<dyn letibot_tools::exec::ProcessHost>>>>,
    /// The parent's configuration, already resolved (workspace, mode, title) by
    /// [`Harness::open_with_registry`] before this was built. Cloned as the base for
    /// each sub session; only the id, title and seat are overridden.
    pub(crate) base: Config,
    /// The shared subagent journal, so a spawn and its finish reach the dashboard's
    /// state file.
    pub(crate) tasks: Arc<crate::tasks::TaskJournal>,
    /// The loaded skills and LSP config, shared with the sub session's `skill`/`lsp`
    /// tools so a subagent sees the same capabilities the parent does.
    pub(crate) skills: Arc<letibot_tools::builtins::skill::SkillRegistry>,
    pub(crate) lsp: Arc<letibot_tools::builtins::lsp::LspConfig>,
    /// The daemon's board map, so a child's `Parts` carries the same one its parent's did: a grandchild's
    /// board must land in the same map the grandparent's `todo_write` resolves through, or a parent could
    /// write one generation of children and not the next.
    pub(crate) child_boards: Arc<crate::child_todos::ChildBoards>,
    /// The daemon's review desk, so a gatekeeper child's own harness registers the tool against the same
    /// desk this session opens its reviews on: that is what makes a reviewer's `review_verdict` reach the
    /// queue that asked it.
    pub(crate) reviews: Arc<letibot_tools::builtins::verdict::ReviewDesk>,
    /// The daemon's Claude Code reviewers (`claude -p`), carried into a child's `Parts` for the
    /// desk's reason: a session that serves the queue polls the runs another session started.
    pub(crate) claude: Arc<crate::mergequeue::review::claude::Runs>,
    /// The subagents this session has started, in the order it started them.
    /// Shared with every clone of this runner - the thread that runs a child
    /// holds one, and so does the tool that collects it.
    pub(crate) slots: TaskSlots,
    /// The daemon's table of every open session's own set and slots, carried into a child's
    /// `Parts` so its own entry lands where the daemon's worker reads.
    pub(crate) trees: super::trees::Trees,
    /// The watcher set a child of THIS session joins. A slot because the runner is built before the
    /// harness has its own `job_watch`; for a root that set is the root's, and for a child it carries the
    /// tree's ROOT and the level above, so a grandchild's `Parts` inherits both without a chain walk.
    pub(crate) tree_watch: Arc<std::sync::Mutex<Option<Arc<crate::jobwatch::JobWatchers>>>>,
    /// The head's answers a child of THIS session asks through: the ask route's half, and a slot for
    /// `tree_watch`'s reason. For a root it is its own head adjudicator's; a child inherits the ROOT's, and
    /// `None` is a tree with no head-wired adjudicator, which a child refuses by name.
    pub(crate) head_answers: Arc<std::sync::Mutex<Option<Arc<crate::answers::Answers>>>>,
    /// The shadow a child's cards are offered to: this session's own when it is an oracle, else the
    /// one the tree handed down - a child has no shadow of its own. `None` on every box with
    /// `[shadow]` off.
    pub(crate) tree_shadow: Option<crate::shadow::TreeShadow>,
    /// The daemon's own server window, as this session last knew it: `None` until it first switches away
    /// from local. A cell shared with the harness because a spawn may ask for `model: "local"` while the
    /// parent is on a cloud provider, and the child must plan against THAT window.
    pub(crate) local_window: Arc<std::sync::Mutex<Option<Option<u64>>>>,
    /// This session's point as it stands NOW, which is the one thing `base` cannot answer: `base` is a
    /// clone taken at open, so a `/mode` mid-session left a child coming up at the point its parent OPENED
    /// at. Written wherever the point moves; read by the spawn, which hands it to the child.
    pub(crate) point: Arc<std::sync::Mutex<letibot_tools::mode::Mode>>,
    /// Vocabularies loaded for other weights, by GGUF path: the spawn cache. A fan-out of children on one
    /// declared model would otherwise load that tokenizer once per child, and a load is seconds. Keyed by
    /// the path `/props` named, so two models never share an entry.
    pub(crate) foreign_vocabs:
        Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, Arc<Vocab>>>>,
    /// The `task_start` children this session has put in a tree, by handle: the ask each was given and the
    /// placement it works in. A record rather than a second look at the child, whose session may be gone by
    /// the time the enqueue needs its brief. Keyed by handle, which is the entry's id, so one child is one row.
    pub(crate) placed: Arc<std::sync::Mutex<Vec<PlacedChild>>>,
    /// Where a finished child's entry is written: the session store, opened lazily and held as a cell, so a
    /// store is not opened for every session that never starts a `task_start` child. The cell is a `Mutex`
    /// because a `rusqlite::Connection` is `Send` and not `Sync`.
    pub(crate) merge_store: Arc<std::sync::Mutex<Option<Store>>>,
    /// This session's plugin host, for what a child of it inherits: a slot because the runner is built
    /// before the daemon opens the session's layers (`tree_watch`'s reason). `None` is a session nobody
    /// gave a host, and then a child inherits nothing and answers no hook.
    pub(crate) plugin_slot: Arc<std::sync::Mutex<Option<Arc<crate::plugins::PluginHost>>>>,
    /// The model its parent is RUNNING on, written by the harness where the fact changes
    /// ([`Harness::set_provider_now`](crate::harness::Harness::set_provider_now)) and read by every
    /// spawn that names no model. A slot for `plugin_slot`'s reason: `base` is a clone taken at open,
    /// and a fallback that moved the parent - off a dead account, say - never reaches it. The first
    /// child dispatched for this fix inherited the dead account that way and failed on its first
    /// call. `None` until the harness is opened; then the parent's own choice, `None` included.
    pub(crate) live_model: Arc<std::sync::Mutex<Option<crate::config::ProviderConfig>>>,
    /// The model this session's SUBAGENTS run on when the operator chose one for them
    /// (`/models NAME --subagents`): the same slot shape as `live_model`, written by
    /// `Harness::apply_subagents_model_choice` and read by every spawn that no `model:` and no role
    /// overrides. `None` = no choice, and the tree's `[subagents] model` decides as it always did.
    pub(crate) subagent_choice: Arc<std::sync::Mutex<Option<String>>>,
    /// The `leticode.toml` reading a spawn's model word comes from, and the fault it has already
    /// said about a reading that did not parse. The spawn re-reads the files - see
    /// [`HarnessTaskRunner::spawn_leticode_now`] - and this is what a file that broke afterwards
    /// falls back to.
    pub(crate) spawn_files: Arc<std::sync::Mutex<SpawnFiles>>,
    /// The daemon's hubs, so a child's card reaches a head attached to any session of this daemon -
    /// `tree_watch`'s shape, one level over.
    pub(crate) hubs:
        std::sync::Arc<std::sync::Mutex<Vec<std::sync::Weak<letibot_sessionlog::Hub>>>>,
    /// The daemon's standing provider troubles, so a child's harness shares the door map with
    /// its parent's and every other session of this daemon.
    pub(crate) provider_troubles: std::sync::Arc<super::comeback::ProviderTroubles>,
}

/// The last `leticode.toml` reading that parsed, and the fault this session has already said about
/// one that did not. Only a spawn's model word reads it; see
/// [`HarnessTaskRunner::spawn_leticode_now`].
#[derive(Default)]
pub(crate) struct SpawnFiles {
    /// The two levels as one, as of the last reading where both parsed.
    good: Option<crate::leticode_config::LeticodeConfig>,
    /// The fault already said, so a file left broken is said once and not per spawn.
    said: Option<String>,
}

/// The two `leticode.toml` levels as one, read NOW from the paths the daemon resolved for them.
///
/// A spawn, the line that discloses it and the `task` schema all ask this rather than
/// `cfg.leticode`, the merge the daemon made once at its own start: the operator moves
/// `subagent_model`, expects the NEXT child to be on it, and the reference names only `[gc]`,
/// `[docker]`, `[firecode]` and `[memory]` as needing a restart. The same precedence as the start
/// read - the user file, the project's over it - so a key means the same thing at both moments.
///
/// A level whose path the start did not record read no file, and there is nothing to re-read: that
/// is what keeps a fixture whose config came from a scratch of its own from picking up this box's
/// `~/.config/letibot/leticode.toml`. It also means a file the operator CREATES after the daemon
/// started waits for a restart, as every other key in this file does under a running daemon.
///
/// A file that stopped parsing keeps its last good copy (in memory, else the on-disk good copy)
/// and the warning is returned once per distinct error; `Err` is only a level with no good copy
/// at all, which the caller answers by keeping what it already had.
pub(crate) struct Now {
    pub config: crate::leticode_config::LeticodeConfig,
    pub warnings: Vec<String>,
}

pub(crate) fn leticode_now(cfg: &Config) -> Result<Now, String> {
    let mut warnings = Vec::new();
    let user = match cfg.leticode_user.path.as_deref() {
        None => cfg.leticode_user.clone(),
        Some(at) => {
            let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                at,
                crate::leticode_config::Level::User,
            );
            if matches!(loaded.kept, crate::leticode_config::Kept::Defaults) {
                return Err(loaded.error.unwrap_or_else(|| loaded.warnings.join("; ")));
            }
            warnings.extend(loaded.warnings);
            loaded.config
        }
    };
    // The merged reading carries only the higher file's path, so the project's is in it when the
    // level says a project file was read - and nowhere else.
    if !cfg.read_project_config || cfg.leticode.level != crate::leticode_config::Level::Project {
        return Ok(Now {
            config: user,
            warnings,
        });
    }
    match cfg.leticode.path.as_deref() {
        None => Ok(Now {
            config: user,
            warnings,
        }),
        Some(at) => {
            let loaded = crate::leticode_config::LeticodeConfig::load_keeping_last_good(
                at,
                crate::leticode_config::Level::Project,
            );
            if matches!(loaded.kept, crate::leticode_config::Kept::Defaults) {
                return Err(loaded.error.unwrap_or_else(|| loaded.warnings.join("; ")));
            }
            warnings.extend(loaded.warnings);
            Ok(Now {
                config: user.overridden_by(&loaded.config),
                warnings,
            })
        }
    }
}

/// One `task_start` child, as the runner remembers it: the two things the enqueue needs and nothing else in
/// this process can answer for, the ask the child was given and where its branch is. The path is inside the
/// placement because the entry's `worktree` column and the placement's `path` are one fact.
#[derive(Debug, Clone)]
pub(crate) struct PlacedChild {
    /// The handle `task_result` collects by, and the id the entry is minted under.
    pub(crate) handle: String,
    /// The prompt the child was spawned with, verbatim.
    pub(crate) brief: String,
    /// Where the child was put: the path, the branch and the base SHA.
    pub(crate) placement: letibot_tools::builtins::task::WorktreePlacement,
}

impl PlacedChild {
    /// The record `start_worktree` keeps for a child, or `None` for one the queue has no business with. A
    /// `task_start` child put in the MAIN tree is not recorded: it works on `main`'s own branch, so there is
    /// no branch to land. A function, so the recording IS the enqueue's rule rather than a copy of it.
    pub(crate) fn of(
        handle: &str,
        brief: &str,
        placement: &letibot_tools::builtins::task::WorktreePlacement,
    ) -> Option<PlacedChild> {
        if placement.main_tree {
            return None;
        }
        Some(PlacedChild {
            handle: handle.to_string(),
            brief: brief.to_string(),
            placement: placement.clone(),
        })
    }
}

/// A subagent's model, resolved from `task`'s `model` argument, symmetrically: the child's model has
/// nothing to do with the parent's. It goes through `slash::models_choice`, the door `/models` uses, so a
/// name a person can type is one a child can run. `local_window` serves `local`; a cloud name the catalogue.
#[derive(Debug)]
pub struct SubagentModel {
    /// What the record says: `local`, or `PROVIDER/MODEL`.
    pub label: String,
    /// `None` is the daemon's own server; `Some` a cloud provider, its key already found.
    pub provider: Option<crate::config::ProviderConfig>,
    /// The window to plan compaction against, `None` when nobody knows one.
    pub window: Option<u64>,
    /// A declared local model the child runs on, instead of the daemon's own server. `provider` cannot carry
    /// one, and overloading `None` to mean either server is the conflation `ModelChoice` was widened to end.
    /// The child tokenizes with the parent's vocabulary when the weights match and the target's otherwise.
    pub local: Option<letibot_provider::keys::LocalModel>,
}

/// The child's window, or the refusal that names the knob: pure, so both halves are testable without a
/// harness. It refuses by NAME rather than by absence, so the model always sees `task` and the sentence
/// says which knob moves. Without it a child inherited the PARENT's window and never compacted.
///
/// `near` is the suggestion a search wants beside a "no": the nearest name this door does carry (see
/// [`letibot_provider::name::nearest_model`]). `task model="deepseek/deepseek-chat"` was refused with
/// nothing to try next, and a model that guessed a name once guesses again (R508, mac1 #4491).
fn child_window_refusal(
    label: &str,
    window: Option<Option<u64>>,
    near: Option<&str>,
) -> Option<String> {
    match window {
        Some(Some(_)) => None,
        _ => Some(format!(
            "nothing was spawned on `{label}`: nobody can name a window for it — not this \
             daemon's own server and not the catalogue `/models` reads — and a child planned \
             against no window is not a child with room: nothing would compact it and it would \
             run to the server's own limit. Name a model that has one{}",
            match near {
                Some(near) => format!("; the nearest name this door carries here is `{near}`"),
                None => String::new(),
            }
        )),
    }
}

/// The suggestion [`child_window_refusal`] carries for `want`, from the catalogue it is handed (the
/// box's, at the call site): `None` for `local`, for a door the catalogue does not answer, and for a
/// name nothing near is worth guessing.
fn nearest_named(
    want: &str,
    providers: Option<&std::path::Path>,
    cat: &letibot_provider::catalogue::Catalogue,
) -> Option<String> {
    letibot_provider::name::nearest_model(want, providers, cat)
}

/// Whether a child will be answered by the same model as its parent: the one condition under which the
/// parent's window is the child's. `None` on both sides is the daemon's own server. This exists so the
/// refusal is not broader than the defect, which was a window inherited from a model it was not running on.
fn runs_on_the_parents_model(
    child: &Option<crate::config::ProviderConfig>,
    parent: &Option<crate::config::ProviderConfig>,
) -> bool {
    match (child, parent) {
        (None, None) => true,
        (Some(c), Some(p)) => c.name == p.name && c.model == p.model,
        _ => false,
    }
}

/// How a child samples, as the project's `leticode.toml` says: `[roles.<seat>]` over `[roles.subagent]`
/// over the measured dense78 numbers. They REPLACE what the config carries rather than merging, or the
/// parent's greedy literal would survive under a profile naming one knob. `sampling` alone; not the window.
fn apply_spawn_parameters(
    sub_cfg: &mut Config,
    leticode: &crate::leticode_config::LeticodeConfig,
    role: &str,
) {
    sub_cfg.sampling = leticode.parameters_for(role).to_sampling();
}

/// The model a child runs on when nobody named one: its parent's. The parent's own provider configuration as
/// it stands, key and all, so a parent given its key by the card does not leave a child that cannot find it
/// again, and `local` when the parent is on this daemon's own server.
///
/// `file` is the session's `providers.toml` - the one its door's `hosting`, `window` and
/// `tail_share` answer to. A parent's door is a name plus that file, so resolving it against the
/// box's own file is how a child of a session with its own `providers.toml` was refused the door
/// its parent was running on. `None` is the box's file, which is every daemon that never named one.
pub(crate) fn inherited_spawn_model_in(
    file: Option<&std::path::Path>,
    parent: &Option<crate::config::ProviderConfig>,
    local_window: Option<Option<u64>>,
) -> Result<SubagentModel, Vec<String>> {
    match parent {
        Some(pc) => provider_model(file, pc.clone()),
        None => subagent_model_in(file, "local", local_window),
    }
}

/// Which model a spawn names, in the order the tree promises: the call's own `model:`, then what the
/// operator chose for THIS session's subagents (`/models NAME --subagents`), then the role's. The
/// session's choice is the operator's and beats the tree's own words - a choice a `[roles.<seat>]
/// model` silently overrode would be a scope nobody could aim - and only a `model:` named on the
/// spawn itself beats the operator. The tree's `[subagents] model` is the caller's last fallback, and
/// `None` here is *nobody named one*: the child inherits the model its parent is running on.
pub(crate) fn spawn_model_named<'a>(
    call: Option<&'a str>,
    session: Option<&'a str>,
    role: Option<&'a str>,
) -> Option<&'a str> {
    call.or(session).or(role)
}

/// See [`SubagentModel`]. `want` is `local`, a declared local model, or
/// `PROVIDER[/MODEL]`.
pub fn subagent_model(
    want: &str,
    local_window: Option<Option<u64>>,
) -> Result<SubagentModel, Vec<String>> {
    subagent_model_in(None, want, local_window)
}

/// `subagent_model` against a named `providers.toml`: the file is a parameter for `models_choice`'s reason,
/// since the declared local models are read from it and a test that cannot name one is a test of whatever
/// happens to be in the operator's config. The public entry point passes `None`, which is the real file.
pub fn subagent_model_in(
    file: Option<&std::path::Path>,
    want: &str,
    local_window: Option<Option<u64>>,
) -> Result<SubagentModel, Vec<String>> {
    let want = want.trim();
    if want == "local" {
        return Ok(SubagentModel {
            label: "local".into(),
            provider: None,
            // The daemon's own server window: the number the parent remembered on its way
            // out to a provider, or whatever `None` means - *nobody measured one* - rather
            // than the cloud model's number wearing the local child's name.
            window: local_window.flatten(),
            // `local` names a DECLARED model; bare `local` is the daemon's own server,
            // which needs no declaration and takes none.
            local: None,
        });
    }
    // One string in, one meaning out: a bare word that names a door is that door and its default
    // model, which is the same answer `/models` and `--model` give. See `provider::name`.
    let (pc, _notes) = crate::slash::models_choice_named(want, None, file).map_err(|lines| {
        let mut out = lines;
        out.push(format!(
            "nothing was spawned on `{want}`; `local` needs no name, and a provider's \
             name is the one `/models` lists"
        ));
        // The other half of the mix-up R484 is about. Reaching here means no provider answered the
        // word, so a host that does is the fact that ends the search rather than a coincidence.
        if let Some(line) = host_instead(want, &letibot_tools::remote::Hosts::load().names()) {
            out.push(line);
        }
        out
    })?;
    let pc = match pc {
        crate::slash::ModelChoice::Metered(pc) => pc,
        // A declared local model seats a child like any other model: `provider` stays `None`, because this IS
        // the local path, and `local` says where it points. The window comes from the block when it states one
        // and is left `None` otherwise, for the caller to measure off that server: this does no network.
        crate::slash::ModelChoice::Local(m) => {
            return Ok(SubagentModel {
                label: m.name.clone(),
                provider: None,
                window: m.profile.window,
                local: Some(m),
            });
        }
        // `local` is handled above by name, so reaching here means the store spelled a
        // local switch some other way - a resolver bug, refused rather than guessed.
        crate::slash::ModelChoice::OwnServer => {
            return Err(vec![format!(
                "`{want}` resolved to no provider and no model"
            )]);
        }
    };
    provider_model(file, pc)
}

/// Is this spawn's word the daemon's OWN server - `local`, and nothing else? A `[model."…"]` block
/// is a local model the file declares, and it is seated by that declaration; `local` alone is a
/// server this session must already have (R511).
fn wants_local(want: &str) -> bool {
    want.trim().eq_ignore_ascii_case("local")
}

/// R509: a spawn's model moved off a door this daemon has been told cannot pay, onto the SAME model
/// on a sibling door of the same vendor that can - `glm/glm-5.4` answered by `glm-coding/glm-5.4`,
/// `deepseek/deepseek-chat` by `deepseek-anthropic/deepseek-chat`. The operator met the alternative:
/// four `task` spawns on a pay-as-you-go `glm` key died of `429 (1113)` - balance exhausted, no
/// resource package - before anything said the account was empty, and the door that worked
/// (`glm-coding`, the coding plan) had to be named by hand.
///
/// `Ok((model, None))` is the ordinary spawn; the `Some` is the sentence its answer carries. `Err` is
/// why nothing on this vendor can serve `want`: the spawn is refused HERE, before a child is started
/// to die, and the sentence names the way out.
///
/// A model the caller NAMED (`glm/glm-4.6`) only moves to a door that carries that same model -
/// answering a different question with a different model is not a fix. A bare family word (`glm`) is
/// a question about the VENDOR, so a sibling door's own model will do, and that is what makes
/// `model: "glm"` land somewhere that answers.
pub(crate) fn the_same_model_where_it_can_pay(
    file: Option<&std::path::Path>,
    want: &str,
    m: SubagentModel,
) -> Result<(SubagentModel, Option<String>), String> {
    let Some(pc) = m.provider.clone() else {
        return Ok((m, None));
    };
    if !super::door_limits::any_door_out_of_balance() && !super::door_limits::any_account_out() {
        return Ok((m, None));
    }
    let account_of = |door: &str| {
        letibot_provider::registry::lookup(door, file)
            .ok()
            .map(|p| p.account())
    };
    let Some(why) = super::door_limits::why_not(
        &pc.name,
        &|| account_of(&pc.name),
        letibot_sessionlog::event::now_ms(),
    ) else {
        return Ok((m, None));
    };
    let Ok(door) = letibot_provider::registry::lookup(&pc.name, file) else {
        return Ok((m, None));
    };
    let model = pc.model.clone().unwrap_or_else(|| {
        let cat = letibot_provider::catalogue::Catalogue::load();
        letibot_provider::name::default_model(door, None, &cat)
    });
    let named_a_model = want.contains('/');
    for other in door
        .family_doors()
        .into_iter()
        .filter(|p| p.name != door.name)
    {
        if super::door_limits::cannot_pay(other.name, &|| account_of(other.name)).is_some() {
            continue;
        }
        let mut spellings = Vec::new();
        if !named_a_model {
            // The vendor's word was the question, so a sibling door's OWN model is the first answer
            // - the model `glm` defaults to is the pay-as-you-go door's pick, and a coding plan is
            // not obliged to serve it.
            spellings.push(other.name.to_string());
        }
        spellings.push(format!("{}/{model}", other.name));
        for spelling in spellings {
            let Ok(candidate) = subagent_model_in(file, &spelling, None) else {
                continue;
            };
            // A child is planned against a window, and `child_window_refusal` is the door that
            // enforces it later: a sibling nobody can name a window for is not a sibling the spawn
            // could have used, so it is not one this says it moved to.
            if candidate.provider.is_none() || candidate.window.is_none() {
                continue;
            }
            let said = format!(
                "It runs on `{}`, not `{}`: {why}. Nothing else about the spawn changed, and the \
                 next turn of it is on the same door.",
                candidate.label, m.label
            );
            return Ok((candidate, Some(said)));
        }
    }
    Err(format!(
        "{why}, so nothing was spawned: no other door of that vendor serves `{model}` on an account \
         that can pay. Top that key up, or name a door that can - `/models` lists them, and \
         `where`/`model` keep a machine and a provider apart."
    ))
}

/// The line a model-name refusal gains when the word the caller typed names a MACHINE instead.
/// `where: host:NAME` and `model: PROVIDER/MODEL` are the same shape - a word, a slash at most -
/// and until R484 a `model: lab2x1/...` was answered with "no provider by that name" and nothing
/// about the hosts.toml that did know it, which is the search the Mac's session paid for. `hosts`
/// is the operator's list, passed in so the sentence is testable without the file; the caller is on
/// an error path where no provider answered the word, so a hit is the word's real home.
pub(super) fn host_instead(want: &str, hosts: &[String]) -> Option<String> {
    let word = want.split('/').next().unwrap_or(want).trim();
    let host = hosts.iter().find(|h| h.eq_ignore_ascii_case(word))?;
    Some(format!(
        "`{host}` is a host in {}, not a provider: `where` names a machine and `model` names a \
         provider. To run the child on that machine, leave `model` out (or name a provider that \
         exists) and pass `where: host:{host}`.",
        letibot_tools::remote::hosts_file().display()
    ))
}

/// A child seated on a provider configuration already in hand: the label and window the
/// catalogue gives it, and the configuration - key included - as it is.
///
/// `file` is the SESSION's `providers.toml`. The preset is where the window, the catalogue's id
/// and the door's own `model` come from, and `registry::lookup` answers for the (name, file) pair:
/// read against the box's own file instead, a door the session names is not there at all, and the
/// spawn is refused for a model its parent is running on.
pub(crate) fn provider_model(
    file: Option<&std::path::Path>,
    pc: crate::config::ProviderConfig,
) -> Result<SubagentModel, Vec<String>> {
    let preset = letibot_provider::registry::lookup(&pc.name, file).map_err(|e| vec![e])?;
    let cat = letibot_provider::catalogue::Catalogue::load();
    let window = preset.window(pc.model.as_deref(), &cat);
    let label = format!(
        "{}/{}",
        pc.name,
        pc.model
            .clone()
            .unwrap_or_else(|| letibot_provider::name::default_model(preset, file, &cat))
    );
    Ok(SubagentModel {
        label,
        provider: Some(pc),
        window,
        local: None,
    })
}

/// The settings row's `mode_source` for a subagent: the row's own vocabulary, plus the clamp sentence when
/// there was one. The clamped case is why this exists, since a child silently at another point than its
/// parent is the state that made this a bug hunt.
pub(crate) fn child_mode_source(why: Option<&str>) -> String {
    const INHERITED: &str = "inherited from the parent session";
    match why {
        None => INHERITED.to_string(),
        Some(why) => format!("{INHERITED}, clamped to what this seat can carry: {why}"),
    }
}

/// Whether a point is one a session hands to a child that is not its own: only `allow-all`
/// consented on this box, the one point that says nothing confines it here. A VM's `allow-all`
/// speaks for its guest, and a confined host's would hand down less boundary than it has.
pub(crate) fn hands_its_point_down(point: letibot_tools::mode::Mode) -> bool {
    point.name == letibot_tools::mode::Mode::ALLOW_ALL_HERE.name
}

/// What a queued child's slot says until it gets a place.
pub(crate) const QUEUED_NOTE: &str = "queued: the `[subagents]` running cap is full; it starts \
     when a running child finishes";

/// The state word a child waiting for a `[subagents]` place is published with, and the one every head
/// draws it by. Its own word and not `running` with a note beside it: the pane draws a state, and a
/// child the cap has parked has not started.
pub(crate) const QUEUED_STATE: &str = "queued";
/// A `task_start` worktree's `.env` files: what was carried into it, and why one was not. Names and
/// paths only - a carried file holds credentials, and this line reaches a head and the store.
pub(crate) const WORKTREE_DOTENV: &str = "worktree_dotenv";

/// A queued child that was stopped before it got a place.
pub(crate) const QUEUED_STOP: &str =
    "stopped while queued for a `[subagents]` place; it never started";

/// What a child whose tools run in a VM is told about building, in the brief rather than in a
/// disclosure nobody opens. MEASURED 2026-11-29: children spent their first rounds probing
/// `firecode` from inside the guest and backgrounding host jobs instead of building there.
pub(crate) const VM_BUILD_BRIEF: &str = "[how to build here] This session's tools run inside a VM, \
     so cargo is the guest's: build and test with `cargo` there, into the target directory in the \
     tree you were given, one crate at a time (`cargo test -p <crate> --lib <filter>`) - the \
     guest's memory holds a crate's test binaries and not the whole workspace's. A host job is not \
     the way round a build: not through `host`, not `firecode` from inside the guest, and not \
     `nohup`.";

/// The line a child's brief carries about the machine its tools run on, or `None` for a child on
/// this box. [`Config::in_a_guest`] is the one spelling of that question - a placement added later
/// answers it there rather than needing a second list here.
pub(super) fn vm_build_note(cfg: &Config) -> Option<&'static str> {
    cfg.in_a_guest().then_some(VM_BUILD_BRIEF)
}

/// The rows a child's brief carries beside the parent's words: the tree each deliverable is worked
/// in, and - in a guest - how to build there. The ONE place that composes them, so a test of "does
/// the line reach the brief" measures the code the spawn runs and not a copy of it.
pub(super) fn brief_rows(
    deliverables: &[deliverable::Deliverable],
    brief_add: Option<&str>,
    cfg: &Config,
) -> Vec<String> {
    let mut rows: Vec<String> = deliverables
        .iter()
        .map(|d| letibot_tools::builtins::task::worktree_brief_with(&d.path, &d.branch, brief_add))
        .collect();
    if let Some(note) = vm_build_note(cfg) {
        rows.push(note.to_string());
    }
    rows
}

/// A running child of `me` already given this objective, named, so the parent collects or steers
/// it instead of starting a second copy of the same work.
pub(crate) fn same_objective_refusal(
    slots: &[(String, Arc<TaskSlot>)],
    me: &str,
    prompt: &str,
) -> Option<String> {
    let want = super::admission::normalised_objective(prompt);
    let (handle, slot) = slots.iter().find(|(_, slot)| {
        slot.owner == me
            && !slot.has_exited()
            && !slot.has_settled()
            && slot.objective.as_deref() == Some(want.as_str())
    })?;
    let label = letibot_tools::builtins::task::subagent_label(slot.slug.as_deref(), handle);
    Some(format!(
        "`{label}` is already running this objective, so a second child for it was not \
         started. `task_result` with task=\"{handle}\" waits for its answer, and \
         `task_message` adds to its brief."
    ))
}

/// What the caps say about a message that would START a turn of a child. See
/// [`HarnessTaskRunner::place_for_a_message`].
enum MessagePlace {
    /// Say the message now: no place was needed (a turn is already running, or the session is not a
    /// child of this tree), or a place was won and is held by the guard.
    Now(PlaceForTheTurn),
    /// `[subagents] when_full = queue`: no place is free yet. Everything the waiter needs travels
    /// here, so the door that starts it takes a message and one bundle rather than six arguments.
    Waits(Waiting),
}

/// A running place taken for the turn a message is about to start, and how to give it back.
///
/// The delivery has four failure arms after the place is taken - a parked child the store cannot
/// reopen, no hub to queue on, a daemon that refuses the submit, a wake that finds the hub closed -
/// and not one of them starts a turn, so the settlement that gives a place back never runs. A permit
/// held on a slot with no turn behind it narrows the tree by one place until the daemon restarts:
/// `max_running` such failures and the tree has no free place and nothing running, and every later
/// spawn waits in `admit_or_wait` for ever.
///
/// So the permit stays HERE until the turn is certain to start, and dropping the guard is what gives
/// it back - one `drop` rather than four `free_place` calls to keep in step with the arms. When the
/// child had no slot of this runner's, [`HarnessTaskRunner::slot_to_hold_a_place`] minted one for the
/// place to live on; a delivery that fails takes that slot out of the tree's table again, or a
/// message that never arrived would leave a slot nothing ever settles holding a child's name.
struct PlaceForTheTurn {
    /// The slot the place is handed to. `None` when no place was needed.
    slot: Option<Arc<TaskSlot>>,
    /// The place itself, until [`Self::delivered`] hands it to the slot.
    permit: Option<super::admission::Permit>,
    /// Whether the slot is this call's own, and comes out of the tree's table if the message is
    /// never delivered.
    minted: bool,
    /// The tree's table, for that removal.
    slots: TaskSlots,
}

impl PlaceForTheTurn {
    /// No place was needed: a turn of this child is already running and holds one, or the session is
    /// not one of this tree's children.
    fn nothing(slots: TaskSlots) -> Self {
        PlaceForTheTurn {
            slot: None,
            permit: None,
            minted: false,
            slots,
        }
    }

    /// The turn is certain to start, so the slot keeps the place and its own settlement gives it
    /// back. Consumes the guard: what is left behind is a permit on a slot, which is the state every
    /// running child is in.
    fn delivered(mut self) {
        if let (Some(slot), Some(permit)) = (self.slot.take(), self.permit.take()) {
            slot.hold(permit);
        }
    }
}

impl Drop for PlaceForTheTurn {
    fn drop(&mut self) {
        // Dropping the permit IS giving the place back - `Permit::drop` decrements the tree's count
        // and wakes the queue - so a delivery that failed owes nothing else here.
        drop(self.permit.take());
        if self.minted
            && let Some(slot) = self.slot.take()
        {
            self.slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, held)| !Arc::ptr_eq(held, &slot));
        }
    }
}

/// A message the caps would not take a place for: what it waits on, and what it is.
struct Waiting {
    /// The place goes to this slot, and the turn that wins it reads its end.
    slot: Arc<TaskSlot>,
    /// Whether that slot is one [`HarnessTaskRunner::slot_to_hold_a_place`] minted for this message,
    /// and comes out of the tree's table again if the delivery fails.
    minted: bool,
    /// The caps the wait is bounded by, as the spawn queued behind them is.
    limits: crate::leticode_config::ChildLimits,
    /// The cap's own words for why it is full, which the answer names.
    which: String,
    /// Whether the child has to be reopened once the place frees.
    reopened: bool,
    /// The `pending_intent` row already written; `None` until the waiter takes the message.
    intent: Option<i64>,
}

/// The children a cap refusal names: the ones in this tree holding a place now.
fn running_children(slots: &[(String, Arc<TaskSlot>)]) -> String {
    let running: Vec<String> = slots
        .iter()
        .filter(|(_, s)| !s.has_exited() && !s.has_settled() && !s.is_queued())
        .map(|(h, s)| {
            format!(
                "`{}`",
                letibot_tools::builtins::task::subagent_label(s.slug.as_deref(), h)
            )
        })
        .collect();
    if running.is_empty() {
        "none (the daemon's other sessions hold the places)".to_string()
    } else {
        running.join(", ")
    }
}

/// The caps' answer for one spawn: a place now, a wait, or a refusal naming the running children.
pub(crate) fn admit_under_caps(
    admission: &Arc<super::admission::Admission>,
    tree: usize,
    limits: crate::leticode_config::ChildLimits,
    slots: &[(String, Arc<TaskSlot>)],
) -> Result<super::admission::Admit, String> {
    use super::admission::Admit;
    let full = match admission.try_admit(tree, limits) {
        Ok(permit) => return Ok(Admit::Now(permit)),
        Err(full) => full,
    };
    if limits.when_full == crate::leticode_config::WhenFull::Queue {
        return Ok(Admit::Wait(limits));
    }
    Err(format!(
        "{}, so this spawn was refused. Nothing was started. Running in this tree: {}. \
         `task_result` on one of them waits for it; spawn again when one finishes.",
        full.which(),
        running_children(slots)
    ))
}

pub(crate) fn subagent_depth_refusal(depth: u32, max: u32) -> Option<String> {
    if depth < max {
        return None;
    }
    Some(format!(
        "this session is at subagent depth {depth} and `--max-subagent-depth` is {max}, so \
         `task` here would open depth {}. Nothing was started. Raise \
         `--max-subagent-depth` (or start the run with it higher) if the tree should go \
         deeper.",
        depth + 1,
    ))
}

/// The git repositories under `root`, at most `depth` directories down, for a refusal to
/// name: a session a level above its repositories is told which ones it can pick. A directory
/// holding `.git` (a directory or a worktree's file) is one, and is not descended into.
pub(crate) fn repos_under(root: &std::path::Path, depth: usize) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else {
        return out;
    };
    let mut dirs: Vec<std::path::PathBuf> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.') && n != "target" && n != "node_modules")
        })
        .collect();
    dirs.sort();
    for d in dirs {
        if d.join(".git").exists() {
            out.push(d);
        } else if depth > 1 {
            out.extend(repos_under(&d, depth - 1));
        }
        if out.len() >= 20 {
            break;
        }
    }
    out
}

/// The repositories a refusal names, relative to the session root: ` Repositories here: `a`,
/// `b/c`.` - or nothing when there are none.
pub(crate) fn name_repos(root: &str, repos: &[std::path::PathBuf]) -> String {
    if repos.is_empty() {
        return String::new();
    }
    let names: Vec<String> = repos
        .iter()
        .map(|p| {
            let rel = p.strip_prefix(root).unwrap_or(p);
            format!("`{}`", rel.display())
        })
        .collect();
    format!(" Repositories here: {}.", names.join(", "))
}

/// Run a git command in a directory and return its stdout, trimmed: the one door `task_start`'s filesystem
/// work goes through, because the tool layer has no git and no exec. `Err` carries the command and its
/// stderr, so a refusal names what was tried and what git said.
pub(crate) fn git_in(dir: &str, args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("git {} could not be run: {e}", args.join(" ")))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A subagent's session id, minted so two children cannot share one: a millisecond clock is not an id
/// source, since three calls in a round land in the same millisecond and `task_result` finds only the first
/// slot under a handle. Nanoseconds plus two guards: the registry, and `handed_out` for a child still opening.
pub(crate) fn mint_sub_id(
    registry: &letibot_sessionlog::registry::Registry,
    parent: &str,
    handed_out: impl Fn(&str) -> bool,
) -> String {
    mint_sub_id_at(registry, parent, crate::config::now_ns(), handed_out)
}

/// [`mint_sub_id`] with the clock stated rather than read, so the collision can be driven in a
/// test without racing a nanosecond.
pub(crate) fn mint_sub_id_at(
    registry: &letibot_sessionlog::registry::Registry,
    parent: &str,
    ns: u128,
    handed_out: impl Fn(&str) -> bool,
) -> String {
    let prefix = letibot_tools::lifecycle::child_prefix(parent);
    let mut id = format!("{prefix}{ns}");
    let mut n = 1u32;
    // Announced as well as held: a spawn that has been handed its handle and has not opened
    // yet owns this id, and minting it again would give two children one name
    // ([`Registry::announce_spawn`]).
    while registry.get(&id).is_some() || registry.opening(&id) || handed_out(&id) {
        n += 1;
        id = format!("{prefix}{ns}-{n}");
    }
    id
}

/// The target's own tokenizer and dialect, for a child seated on other weights: built by the spawn path from
/// the same decision a session switch makes, so the child's `Parts` and row name the target and not the
/// daemon's weights. The config is seated from the decision itself (`seat_local_model`), as a daemon's start is.
struct ForeignWeights {
    vocab: Arc<Vocab>,
    wiring: Arc<Wiring>,
    dialect: crate::dialect::Dialect,
}

/// Whether a store row with no `subagent_run` record is one of the harness's own agents rather than
/// a child this session spawned. The tree's shadow hangs off the session it watches and gets no
/// record - nobody spawned it - so `task_result` would list it as a child whose record was lost.
/// The store read carries the id, the seat and the title, and no origin: no arm of
/// [`letibot_sessionlog::is_daemon_helper`] reads one.
pub(crate) fn is_a_daemon_helper(child: &letibot_tokencore::store::UnrecordedChild) -> bool {
    letibot_sessionlog::is_daemon_helper(&letibot_sessionlog::GroupRow {
        id: &child.id,
        parent: None,
        origin: letibot_sessionlog::SessionOrigin::Operator,
        role: child.role.as_deref(),
        title: child.title.as_deref().unwrap_or(""),
    })
}

impl HarnessTaskRunner {
    /// A warning said on THIS session's hub, so a placement's own line reaches the reader looking
    /// at the session it is about and nowhere else. The daemon's list is the one held here; the
    /// hub is found by the session id it was opened under, and a hub that has gone says nothing.
    fn say_here(&self, code: &str, detail: String) {
        let hubs = self.hubs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hub) = hubs
            .iter()
            .filter_map(|h| h.upgrade())
            .find(|h| h.session_id() == self.base.session_id)
        {
            hub.warn(code.to_string(), detail);
        }
    }

    /// This session's slot for one handle, if it started one under that name; `None` is a handle this runner
    /// never minted, the same answer `collect` gives as `Unknown`. A helper rather than a fourth copy of the
    /// lookup, which `send` and `collect` both read.
    fn reopen_parked(&self, handle: &str) -> Result<Arc<Hub>, String> {
        let stored = self.registry.resumable(handle).ok_or_else(|| {
            format!(
                "`{handle}` was parked (idle, its session kept in the store) and the store has no \
                 row for it now, so it cannot be reopened. Nothing was sent."
            )
        })?;
        let parent = stored
            .parent_session_id
            .clone()
            .or_else(|| Some(self.base.session_id.clone()));
        match self.registry.create_under(
            handle,
            stored.title.clone(),
            stored.wiring.clone(),
            parent,
        ) {
            Ok(hub) => Ok(hub),
            Err(letibot_sessionlog::registry::CreateError::Exists(_)) => {
                self.registry.get(handle).ok_or_else(|| {
                    format!("`{handle}` was reopened and closed again at once. Nothing was sent.")
                })
            }
            Err(e) => Err(format!(
                "`{handle}` was parked and could not be reopened: {e}. Nothing was sent."
            )),
        }
    }

    /// The duplicate rule and the caps, decided before anything is minted or recorded. The review
    /// queue's reviewers are outside the caps: `[queue] reviewers_at_once` is theirs.
    fn admit_spawn(&self, prompt: &str) -> Result<super::admission::Admit, String> {
        let slots = self.slots.lock().expect("task slots").clone();
        if let Some(why) = same_objective_refusal(&slots, &self.base.session_id, prompt) {
            return Err(why);
        }
        if self.base.session_id == crate::sessions::gatekeeper::session(&self.base.workspace) {
            return Ok(super::admission::Admit::Exempt);
        }
        admit_under_caps(
            &self.trees.admission,
            super::admission::tree_key(&self.slots),
            self.base.leticode.child_limits(),
            &slots,
        )
    }

    /// A place for a child whose place was never this tree's to sell: the review queue's reopen of
    /// a recorded run, which `[queue] reviewers_at_once` caps on its own.
    fn forced_admit(&self) -> super::admission::Admit {
        super::admission::Admit::Now(
            self.trees
                .admission
                .force(super::admission::tree_key(&self.slots)),
        )
    }

    /// Where a restored child stands with the caps. Its daemon went away and its running place
    /// went with it, so as far as the cap is concerned this turn is a NEW running child: it takes a
    /// place when the tree has one and waits for one otherwise, exactly as a spawn does. It is
    /// never refused — `when_full = refuse` answers a spawn the model asked for, and a child whose
    /// work outlived its daemon is not that. Waiting is also what a reader can see: the row says
    /// `queued` until the place arrives, so a parent waiting on its turn end waits on a fact.
    fn restore_admit(&self) -> super::admission::Admit {
        let limits = self.base.leticode.child_limits();
        match self
            .trees
            .admission
            .try_admit(super::admission::tree_key(&self.slots), limits)
        {
            Ok(permit) => super::admission::Admit::Now(permit),
            Err(_) => super::admission::Admit::Wait(limits),
        }
    }

    /// Where a message stands with the caps when it is the thing that STARTS the child's turn.
    ///
    /// A child's answer gave its running place back (`settle_with`: "a child that has answered no
    /// longer holds a running place"), and a message that opens a turn of it now puts another
    /// RUNNING child into a tree whose places the cap has already sold out - which is how a tree
    /// capped at three ends up with five. Both message paths are this one: a parked child reopened,
    /// and an idle one woken. A turn already in flight holds its place and the message joins it at a
    /// round boundary, and a live session that is not a child of this tree is nobody's place. The
    /// restart-restore door is its sibling ([`Self::restore_admit`]): the daemon that held that
    /// child is gone and its place went with it, so a restored child waits for a place too.
    fn place_for_a_message(
        &self,
        handle: &str,
        slot: Option<Arc<TaskSlot>>,
        reopened: bool,
        running: bool,
    ) -> Result<MessagePlace, String> {
        // A running turn holds the place this message would ask for; a session with no slot and no
        // parked row is a peer, not a child of this tree.
        if running || !(slot.is_some() || reopened) {
            return Ok(MessagePlace::Now(PlaceForTheTurn::nothing(
                self.slots.clone(),
            )));
        }
        // A child whose turn ended with its place still held (`settle_waiting`) already counts as
        // one of the running: taking a second place for it would be two for one child, and `hold`
        // would drop the permit it has. The review queue's gatekeeper is outside the caps for its
        // spawns (`[queue] reviewers_at_once`), so its messages are outside them too.
        if slot.as_ref().is_some_and(|s| s.holds_a_place())
            || self.base.session_id == crate::sessions::gatekeeper::session(&self.base.workspace)
        {
            return Ok(MessagePlace::Now(PlaceForTheTurn::nothing(
                self.slots.clone(),
            )));
        }
        let limits = self.base.leticode.child_limits();
        let slots = self.slots.lock().expect("task slots").clone();
        let permit = match self
            .trees
            .admission
            .try_admit(super::admission::tree_key(&self.slots), limits)
        {
            Ok(permit) => permit,
            Err(full) => {
                if limits.when_full == crate::leticode_config::WhenFull::Queue {
                    // The place is not free yet. The message waits with the turn, as a spawn queued
                    // behind the cap waits, and the same cap wakes it.
                    let (slot, minted) = match slot {
                        Some(slot) => (slot, false),
                        None => (self.slot_to_hold_a_place(handle), true),
                    };
                    return Ok(MessagePlace::Waits(Waiting {
                        slot,
                        minted,
                        limits,
                        which: full.which(),
                        reopened,
                        intent: None,
                    }));
                }
                return Err(format!(
                    "{}, so this message starts no turn of `{handle}`. Nothing was sent. \
                     Running in this tree: {}. Say it again when one finishes, or `task_result` on \
                     one of them waits for it.",
                    full.which(),
                    running_children(&slots)
                ));
            }
        };
        let (slot, minted) = match slot {
            Some(slot) => (slot, false),
            // A child this runner holds no slot for - its thread and its row are gone and the
            // store's row is all that is left - still needs an owner for the place, or the permit
            // would be freed at once and the turn would run uncapped. This is the shape
            // `bring_back_recorded` uses for the same child.
            None => (self.slot_to_hold_a_place(handle), true),
        };
        Ok(MessagePlace::Now(PlaceForTheTurn {
            slot: Some(slot),
            permit: Some(permit),
            minted,
            slots: self.slots.clone(),
        }))
    }

    /// A slot of this session's to hold a running place for `handle`, in the tree's table so the
    /// place has an owner that the turn's own settlement frees. Only for a child the runner has no
    /// slot of its own for; a child that has one holds its place there.
    fn slot_to_hold_a_place(&self, handle: &str) -> Arc<TaskSlot> {
        let slot = std::sync::Arc::new(TaskSlot::new(&self.base.session_id));
        self.slots
            .lock()
            .expect("task slots")
            .push((handle.to_string(), slot.clone()));
        slot
    }

    /// A message the caps would not take a place for: its intent row is already written, so it is
    /// KEPT, and this is the thread that waits for the place and then delivers it - the same door a
    /// spawn queued behind the cap waits at, woken by the place a settling child frees. The parked
    /// child is reopened THEN and not before: a child that never gets a place is never woken into a
    /// full tree.
    fn say_it_when_a_place_frees(
        &self,
        handle: &str,
        text: &str,
        waiting: Waiting,
    ) -> Result<String, String> {
        let me = self.clone();
        let asked_for = handle.to_string();
        let text = text.to_string();
        let Waiting {
            slot,
            minted,
            limits,
            which,
            reopened,
            intent,
        } = waiting;
        std::thread::Builder::new()
            .name(format!(
                "task_message-{}",
                letibot_sessionlog::registry::short_id(&asked_for)
            ))
            .spawn(move || {
                let tree = super::admission::tree_key(&me.slots);
                let got = me
                    .trees
                    .admission
                    .admit_or_wait(tree, limits, || slot.was_killed() || me.registry.is_stopping());
                // Taken out of the tree while it waited, or the daemon is going: the message stays
                // what it was when it was said - KEPT in the store, read when the session next
                // opens - and the place this thread never won was never taken. What the guard still
                // owes is the slot a minted one left in the table.
                let permit = got.filter(|_| !slot.was_killed());
                let won = permit.is_some();
                let held = PlaceForTheTurn {
                    slot: Some(slot),
                    permit,
                    minted,
                    slots: me.slots.clone(),
                };
                // And a delivery that fails gives its place back the same way the immediate door's
                // does: nothing starts the child's turn, so nothing would ever settle the permit.
                if won && me.deliver_what_waited(&asked_for, &text, intent, reopened) {
                    held.delivered();
                }
            })
            .map(|_| {
                // A parked child is reopened when the place frees and not before: a child woken into
                // a full tree would be a session nothing ever admitted.
                let then = if reopened {
                    " It is reopened when one frees, not before."
                } else {
                    ""
                };
                format!(
                    "`{handle}` was told, as `{}`: its turn is not running, so starting one needs a \
                     running place and {which}.{then} The message is KEPT in the store and waits for \
                     a place; when one frees it is delivered and starts the child's turn - it hears \
                     this then, not now, and `task_result` reads where it has got to.",
                    self.base.session_id
                )
            })
            .map_err(|e| {
                format!(
                    "the message could not wait for a `[subagents]` place: {e}. It is KEPT in the \
                     store and its session reads it when it next opens; say it again to have it \
                     wait for a place."
                )
            })
    }

    /// The delivery `send` would have made, once a place is won: reopen the parked child if it is
    /// still closed, queue the message on its hub, wake its reader. The intent was written before
    /// the wait, so a delivery that cannot be made here loses nothing - the child reads what was
    /// kept when its session next opens - and the parent is told on its own hub.
    ///
    /// `false` is "nothing was delivered", and it is what the caller's guard reads to give the place
    /// back: no turn will start, so nothing would ever settle the permit it won.
    fn deliver_what_waited(
        &self,
        handle: &str,
        text: &str,
        intent: Option<i64>,
        reopened: bool,
    ) -> bool {
        let hub = match self.registry.get(handle) {
            Some(hub) => hub,
            None if reopened => match self.reopen_parked(handle) {
                Ok(hub) => hub,
                Err(why) => {
                    self.say_here(
                        "task_message_waited_not_reopened",
                        format!(
                            "{why} The message that waited for a place was not queued; it is KEPT \
                             in the store and `{handle}` reads it when its session next opens."
                        ),
                    );
                    return false;
                }
            },
            None => {
                self.say_here(
                    "task_message_waited_not_reopened",
                    format!(
                        "`{handle}` has no session to queue on any more, so the message that waited \
                         for a place was not queued. It is KEPT in the store and its session reads \
                         it when it next opens."
                    ),
                );
                return false;
            }
        };
        let frame = hub.submit(
            letibot_sessionlog::hub::DAEMON_SUBMITTER,
            format!(
                "task_message-{}",
                letibot_sessionlog::registry::short_id(handle)
            ),
            0,
            CommandKind::Message {
                from: self.base.session_id.to_string(),
                text: text.to_string(),
                intent,
            },
        );
        match frame {
            // The intent row is already written, and the answer says the same either way; the
            // parent hears here that the wake did not land.
            letibot_sessionlog::ServerFrame::Accepted { .. } => {
                if !hub.wake_its_own_reader() {
                    self.say_here(
                        "task_message_waited_unwoken",
                        format!(
                            "`task_message` reached `{handle}` after its wait but its reader was \
                             not woken; the message is queued and the child takes it at its next \
                             boundary."
                        ),
                    );
                    // The hub is closed: no reader takes the queue, so no turn starts.
                    return false;
                }
                true
            }
            other => {
                self.say_here(
                    "task_message_waited_not_queued",
                    format!(
                        "`task_message` did NOT reach `{handle}` after its wait: the daemon answered \
                         {other:?}. Nothing was sent - the intent is still KEPT, and `task_message` is \
                         the way to say it."
                    ),
                );
                false
            }
        }
    }

    fn heir(&self) -> Option<Arc<dyn letibot_tools::exec::ProcessHost>> {
        self.heir.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The model a child with none named runs on: the one its parent is running on NOW, as the
    /// harness last wrote it - a fallback's move included. Seeded with the opening choice where
    /// the runner is built, so it is never unwritten: `None` IS the daemon's own server, and
    /// `base` is never read for a model - a session that went back to `local` after opening on a
    /// cloud door has `base.provider` still set, and that is the model it just left.
    pub(crate) fn the_parents_model(&self) -> Option<crate::config::ProviderConfig> {
        self.live_model
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether the store holds `handle` as a child of this session with no live hub: what a
    /// message may reopen after the child's thread or its daemon has gone.
    fn stored_child_of_mine(&self, handle: &str) -> bool {
        self.registry
            .resumable(handle)
            .is_some_and(|b| b.parent_session_id.as_deref() == Some(self.base.session_id.as_str()))
    }

    /// The file's answer for this spawn, read now; a reading that stopped parsing leaves the last
    /// good one standing, which [`Self::stands_after_a_bad_read`] says once rather than per spawn.
    fn spawn_leticode_now(&self) -> crate::leticode_config::LeticodeConfig {
        let read = match leticode_now(&self.base) {
            Ok(read) => read,
            Err(why) => return self.stands_after_a_bad_read(why),
        };
        for w in &read.warnings {
            self.say_here("config_fallback", w.clone());
        }
        let merged = read.config;
        self.spawn_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .good = Some(merged.clone());
        merged
    }

    /// A reading that does not parse changes nothing: the last good one stands - `base.leticode`,
    /// what the daemon read at its own start, if none - and the fault is said once, not per spawn.
    /// A file the operator broke mid-edit is no reason to refuse a child that could have run.
    fn stands_after_a_bad_read(&self, why: String) -> crate::leticode_config::LeticodeConfig {
        let mut files = self.spawn_files.lock().unwrap_or_else(|e| e.into_inner());
        let first_time = files.said.as_deref() != Some(why.as_str());
        if first_time {
            files.said = Some(why.clone());
        }
        let stands = files
            .good
            .clone()
            .unwrap_or_else(|| self.base.leticode.clone());
        drop(files);
        if first_time {
            self.say_here(
                "spawn_config_unreadable",
                format!(
                    "{why} - the last good `leticode.toml` reading stands for a spawn's \
                        model, and no child was refused."
                ),
            );
        }
        stands
    }

    /// R509: the model word this spawn names, before it is resolved - the call's `model:`, then what
    /// the operator chose for this session's subagents, then the role's, then the tree's. One door,
    /// because [`Self::relocate_a_spawn`] and `run_to_completion` must not disagree about which word
    /// decides where a child lands.
    fn the_word_this_spawn_names(
        &self,
        spec: &letibot_tools::builtins::task::TaskSpec,
        profile: &letibot_tools::profiles::Profile,
    ) -> Option<String> {
        let session_choice = self
            .subagent_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        spawn_model_named(
            spec.model.as_deref(),
            session_choice.as_deref(),
            profile.model.as_deref(),
        )
        .map(str::to_string)
        .or_else(|| {
            self.spawn_leticode_now()
                .spawn_model(profile.seat())
                .map(str::to_string)
        })
    }

    /// The Claude Code choice this spawn names, checked against the seat the child would get:
    /// `None` when the word is no `claude[/model]`. The provider resolver reads `claude` as the
    /// metered API, so this is asked first, at the check and at the spawn alike.
    fn claude_child(
        &self,
        spec: &letibot_tools::builtins::task::TaskSpec,
        profile: &letibot_tools::profiles::Profile,
    ) -> Option<Result<crate::claude_engine::Choice, String>> {
        use letibot_tools::builtins::task::Placement;
        let want = self.the_word_this_spawn_names(spec, profile)?;
        let choice = crate::claude_engine::Choice::parse(want.trim())?;
        let downgrade = match &profile.access {
            Some(access) => self.base.downgrade.and(&spec.downgrade).and(access),
            None => self.base.downgrade.and(&spec.downgrade),
        };
        let point = self.point();
        let seat = crate::claude_engine::Seat {
            depth: self.base.depth + 1,
            narrowed: !downgrade.deny.is_empty() || spec.perimeter.is_some(),
            here: matches!(spec.placement, Placement::Host)
                && matches!(self.base.placement, Placement::Host)
                && self.base.vm_attach.is_none(),
            point: point.name,
        };
        Some(match crate::claude_engine::seat_refusal(seat) {
            Some(why) => Err(format!("nothing was spawned on `{}`: {why}", choice.name())),
            None => Ok(choice),
        })
    }

    /// R511: the model word this spawn names, RESOLVED and checked before the child exists.
    ///
    /// A word no door answers is refused HERE and not on the child's thread: three spawns were spent
    /// on the Mac finding that out - `darwin` read as a machine, `local` on a daemon with no local
    /// vocabulary, and `darwin/darwin`, which started and died of `404 Unknown model id`. The thread
    /// cannot answer it better than this one: it has the same word and no more time.
    ///
    /// `Ok(None)` is the ordinary spawn. `Ok(Some(..))` is R509's move, with the sentence the answer
    /// carries. `Err` is the refusal, before a handle is minted.
    fn relocate_a_spawn(
        &self,
        spec: &letibot_tools::builtins::task::TaskSpec,
        profile: &letibot_tools::profiles::Profile,
    ) -> Result<Option<(String, String)>, String> {
        if let Some(claude) = self.claude_child(spec, profile) {
            return claude.map(|_| None);
        }
        let Some(want) = self.the_word_this_spawn_names(spec, profile) else {
            // Nobody named one: the child inherits the model its parent is answering on, and a door
            // this session is already using is one the turn's own check covers.
            return Ok(None);
        };
        // `local` when this session's engine tokenizes with the BYTE vocabulary: no local model can
        // be seated, and the child's first turn would die of it. The same fact `set_provider_now`
        // refuses a `/models local` on.
        if wants_local(&want)
            && let Some(why) = self.no_local_model_seated()
        {
            return Err(why);
        }
        let m = subagent_model_in(self.base.providers_file.as_deref(), &want, None).map_err(
            |lines| {
                let mut said = lines;
                said.push(format!(
                    "Nothing was spawned. The doors this box can answer on: {}.",
                    letibot_provider::doors::seated_line(self.base.providers_file.as_deref())
                ));
                said.join("; ")
            },
        )?;
        // The word resolved to a spelling that is not the one typed - a bare door, or a prefix of
        // one door's name. Said, so the pick is never hidden: the operator's report was a spawn
        // answer reading `as darwin/darwin` about something else entirely (R511).
        let resolved = (m.label != want.trim()).then(|| {
            let said = format!(
                "It runs on `{}`: `{want}` names that door rather than a model of its own. Nothing \
                 else about the spawn changed, and the next turn of it is on the same door.",
                m.label
            );
            (m.label.clone(), said)
        });
        if !super::door_limits::any_door_out_of_balance() && !super::door_limits::any_account_out()
        {
            return Ok(resolved);
        }
        match the_same_model_where_it_can_pay(self.base.providers_file.as_deref(), &want, m)? {
            (_, None) => Ok(resolved),
            (moved, Some(said)) => Ok(Some((moved.label, said))),
        }
    }

    /// Why `local` is no model for a child of this session, or `None` when it is one: a session whose
    /// engine tokenizes with the byte vocabulary has no local server to seat a child on, which is
    /// `NO_VOCAB_FOR_LOCAL`'s fact read at the spawn (R511).
    fn no_local_model_seated(&self) -> Option<String> {
        if !self.vocab.is_bytes() {
            return None;
        }
        let doors = letibot_provider::doors::seated_line(self.base.providers_file.as_deref());
        Some(format!(
            "`local` is no model this session can give a child: {why} Nothing was spawned, and the \
             doors this box can answer on are: {doors}.",
            why = super::models::NO_VOCAB_FOR_LOCAL
        ))
    }

    fn slot(&self, handle: &str) -> Option<Arc<TaskSlot>> {
        self.slots
            .lock()
            .expect("task slots")
            .iter()
            .find(|(h, _)| h == handle)
            .map(|(_, s)| s.clone())
    }

    /// This runner's store, for the children's records - the same lazily opened connection
    /// the merge queue's enqueue uses (`merge_store`), so a runner holds one. `None` without a
    /// store: nothing is recorded and nothing can be brought back.
    fn run_store(&self) -> Option<crate::subagent_record::RunStore> {
        self.base
            .store_at()
            .map(|at| crate::subagent_record::RunStore {
                at,
                cell: self.merge_store.clone(),
            })
    }

    /// What was said to a child that never started is dropped with it: an intent left open would be
    /// delivered to nothing for ever, and the senders are told on this session's hub. Never during
    /// the daemon's orderly stop, when the child comes back with its messages. Answers the count.
    fn drop_the_messages_of_a_child_that_never_started(&self, handle: &str) -> usize {
        if self.registry.is_stopping() {
            return 0;
        }
        let Some(store) = self.run_store() else {
            return 0;
        };
        let dropped = store.with(|s| {
            s.drop_open_intents(
                handle,
                IntentKind::Message,
                "dropped: the child was stopped before it started",
                letibot_sessionlog::registry::now_ms(),
            )
            .map_err(|e| e.to_string())
        });
        match dropped {
            Ok(rows) if rows.is_empty() => 0,
            Ok(rows) => {
                let by: Vec<String> = rows.iter().map(|r| r.from_who.clone()).collect();
                self.say_here(
                    "task_message_dropped",
                    format!(
                        "`{handle}` was stopped before it started, and the {} message(s) sent to it \
                         were dropped with it (from {}). A child that never opens never reads them.",
                        rows.len(),
                        by.join(", ")
                    ),
                );
                rows.len()
            }
            Err(why) => {
                eprintln!("  {handle} · its kept messages could not be dropped ({why})");
                0
            }
        }
    }

    /// The message as a `pending_intent` row for `handle`: what a restart delivers if the queue it
    /// goes on next is lost with the daemon. `None` without a store, or when the write was refused -
    /// said, and the message still goes the live way (`record_start`'s rule for a refused row).
    fn put_message_intent(&self, handle: &str, text: &str) -> Option<i64> {
        let store = self.run_store()?;
        let now = letibot_sessionlog::registry::now_ms();
        let payload = serde_json::to_string(&super::MessagePayload {
            from: self.base.session_id.clone(),
            text: text.to_string(),
            sent_ms: now,
        })
        .unwrap_or_else(|_| "{}".into());
        let put = store.with(|s| {
            s.put_intent(
                &NewIntent {
                    session_id: handle,
                    kind: IntentKind::Message,
                    coalesce: "",
                    payload: &payload,
                    from_who: &self.base.session_id,
                    issued_ms: now,
                },
                Join::Coalesce,
                now,
            )
            .map(|p| p.id)
            .map_err(|e| e.to_string())
        });
        match put {
            Ok(id) => Some(id),
            Err(why) => {
                self.say_here(
                    "task_message_not_kept",
                    format!(
                        "a message to `{handle}` was sent on its session's queue but could not be \
                         written to the store ({why}), so a restart before it is read loses it."
                    ),
                );
                None
            }
        }
    }

    /// `task_message` to a child that has not opened: nothing to queue on, so the message is kept in
    /// the store and the child reads it after its brief when it starts. The acceptance names the state
    /// (queued for a place, or opening its placement) and how many of this session's messages wait.
    fn keep_a_message_for_a_child_not_open(
        &self,
        handle: &str,
        text: &str,
        slot: Arc<TaskSlot>,
    ) -> Result<String, String> {
        let Some(store) = self.run_store() else {
            return Err(format!(
                "`{handle}` has not opened yet and this session has no store to keep a message \
                 in: a message can only be queued on a session that has opened. It is not gone: \
                 nothing needs dispatching again. Nothing was sent; say it once the child is \
                 running, or wait on it."
            ));
        };
        let Some(_) = self.put_message_intent(handle, text) else {
            return Err(format!(
                "`{handle}` has not opened yet and the message for it could not be written to the \
                 store, so nothing holds it. It is not gone: nothing needs dispatching again. \
                 Nothing was sent; say it once the child is running, or wait on it."
            ));
        };
        let waiting = store
            .with(|s| {
                s.open_intents(handle, IntentKind::Message)
                    .map(|v| v.len())
                    .map_err(|e| e.to_string())
            })
            .unwrap_or(1);
        let state = if slot.is_queued() {
            "queued for a `[subagents]` place"
        } else {
            "still opening its placement (a VM boots and its tree is copied in first)"
        };
        Ok(format!(
            "`{handle}` is {state} and has not opened, so nothing can be queued on a session that \
             does not exist yet. The message is KEPT instead: written to the store now, and the \
             child reads it after its brief the moment it starts - or after the restart notice, if \
             this daemon stops first. {waiting} message(s) of yours are waiting for it; it is not \
             gone, and nothing needs dispatching again. `task_result` reads where it has got to."
        ))
    }

    /// This session's children the store names and the record does not, with the store's own window so this
    /// and `unrecorded_child` cannot disagree. The review queue's session is not asked, for the reason its
    /// children are not recorded: a reviewer is the queue's, and on this box it has 447 unrecorded.
    fn unrecorded_children(&self) -> Vec<letibot_tokencore::store::UnrecordedChild> {
        if self.base.session_id == crate::sessions::gatekeeper::session(&self.base.workspace) {
            return Vec::new();
        }
        let Some(store) = self.run_store() else {
            return Vec::new();
        };
        let me = self.base.session_id.clone();
        store
            .with(|s| s.children_without_runs(&me).map_err(|e| e.to_string()))
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !is_a_daemon_helper(c))
            .collect()
    }

    /// [`Self::unrecorded_children`] for one handle - the same gatekeeper rule and the same store,
    /// and the same window (the store's own): the keyed read answers for a child from before the
    /// store recorded any, and says which class it is in rather than dropping it.
    fn unrecorded_child(&self, handle: &str) -> Option<letibot_tokencore::store::UnrecordedChild> {
        if self.base.session_id == crate::sessions::gatekeeper::session(&self.base.workspace) {
            return None;
        }
        let store = self.run_store()?;
        let me = self.base.session_id.clone();
        store
            .with(|s| s.child_without_run(&me, handle).map_err(|e| e.to_string()))
            .ok()
            .flatten()
            .filter(|c| !is_a_daemon_helper(c))
    }

    /// Write a fresh child's row (`running`, owned by this daemon) and hand back the record its slot moves.
    /// The review queue's reviewers are not recorded, since a resumed reviewer beside the one the queue starts
    /// would be two verdicts on one branch. A row that cannot be written is said, and the child starts anyway.
    fn record_start(
        &self,
        sub_id: &str,
        prompt: &str,
        spec: &letibot_tools::builtins::task::TaskSpec,
    ) -> Option<crate::subagent_record::SubagentRecord> {
        if self.base.session_id == crate::sessions::gatekeeper::session(&self.base.workspace) {
            return None;
        }
        let store = self.run_store()?;
        let now = letibot_sessionlog::registry::now_ms();
        let run = letibot_tokencore::store::SubagentRun {
            child_id: sub_id.to_string(),
            parent_id: self.base.session_id.clone(),
            state: "running".into(),
            prompt: prompt.to_string(),
            spec_json: crate::subagent_record::RecordedSpec::of(spec).to_json(),
            instance: self.registry.instance().to_string(),
            resumes: 0,
            outcome: None,
            later_answer: None,
            delivered: false,
            // Not stopped: this row is a child starting, and a `killed` row's cause belongs to no
            // other state.
            stopped_by: None,
            started_ms: now,
            updated_ms: now,
        };
        if let Err(why) = store.with(|s| s.put_subagent_run(&run).map_err(|e| e.to_string())) {
            eprintln!(
                "  {sub_id} · not recorded ({why}); it runs, and a daemon restart will not bring \
                 it back"
            );
            // The row is kept rather than dropped: a busy store is a moment and not a verdict. The child's own
            // settlement, kill or later turn writes this row, so a spawn that lost the write still leaves a
            // record, and a child that never gets that far is still named by its session.
            return Some(crate::subagent_record::SubagentRecord {
                store,
                child: sub_id.to_string(),
                registry: self.registry.clone(),
                pending: Some(run),
            });
        }
        Some(crate::subagent_record::SubagentRecord {
            store,
            child: sub_id.to_string(),
            registry: self.registry.clone(),
            pending: None,
        })
    }

    /// The row of a child that has not opened a session, with the facts the SPAWN knows and no more:
    /// no seat yet, and the call's own model rather than the one the child would have resolved to.
    /// One door for both of its states - `queued` at the spawn, `failed` when it ends unopened.
    fn publish_unopened(
        &self,
        sub_id: &str,
        slot: &TaskSlot,
        task: &str,
        model: &str,
        state: &str,
        said: &str,
    ) {
        let Some(hub) = self.registry.get(&self.base.session_id) else {
            return;
        };
        hub.publish(SessionEvent::Subagent {
            subagent_id: sub_id.to_string(),
            state: state.to_string(),
            prompt: said.to_string(),
            role: String::new(),
            task: task.to_string(),
            model: model.to_string(),
            answer: None,
            slug: slot.slug.clone().unwrap_or_default(),
        });
    }

    /// A child that never opened has no turn to say how it ended, so its row would read `queued` for
    /// ever. The thread's exit says it instead, once and only when the turn did not: `failed`, what
    /// the slot settles as and the word every head's table draws, with the words saying which it was.
    fn publish_an_unopened_ending(
        &self,
        sub_id: &str,
        slot: &TaskSlot,
        task: &str,
        model: &str,
        why: &str,
    ) {
        if !slot.claim_ending() {
            return;
        }
        slot.an_ending_has_been_said();
        self.publish_unopened(sub_id, slot, task, model, "failed", why);
    }

    /// The ending of a child whose row is still reading `stopping`. The child's own thread says it, at
    /// its exit, because the turn is not the only thing that ends a child and the arms that do it
    /// silently are the ones `job_kill` reaches: a child that had ALREADY answered and was stopped
    /// afterwards (`ChildExit::Stopped`, whose ending was claimed and so is beyond every other door),
    /// and a child stopped while it WAITED on a job, which settles without a word of its own.
    ///
    /// Once only, and only for a row that is open: [`TaskSlot::a_stopping_row_is_open`] is the take,
    /// so a child that ended on its own word (which cleared the row) or that reaches here twice says
    /// nothing the second time. NOT said while the daemon is ending: a stop during an orderly shutdown
    /// is the daemon's act and not the child's, and the next daemon resumes this one into its tree -
    /// the same rule `finish_child_thread` reads before reaping, and for the same reason.
    fn say_a_stopped_childs_ending(&self, sub_id: &str, slot: &TaskSlot) {
        if !slot.a_stopping_row_is_open() || self.registry.is_stopping() {
            return;
        }
        // The slot's own last word if it has one - a wait stopped mid-flight settles with the sentence
        // for that case - and the kill's words otherwise, which is the child that had already answered.
        let why = slot
            .settled_status()
            .map(|s| slot.as_settled(s))
            .and_then(|s| match s {
                letibot_tools::builtins::task::TaskStatus::Failed { why } => Some(why),
                letibot_tools::builtins::task::TaskStatus::Killed { why, .. } => Some(why),
                _ => None,
            })
            .unwrap_or_else(|| STOPPED_NOT_AN_ANSWER.to_string());
        // Every other field empty, as `publish_stopping` leaves them: the row keeps the name, task and
        // model it already has, and only its state and its words move.
        if let Some(hub) = self.registry.get(&self.base.session_id) {
            hub.publish(SessionEvent::Subagent {
                subagent_id: sub_id.to_string(),
                state: "failed".to_string(),
                prompt: why,
                role: String::new(),
                task: String::new(),
                model: String::new(),
                answer: None,
                slug: slot.slug.clone().unwrap_or_default(),
            });
        }
    }

    /// A child's thread is over. One door for the two acts its exit owes - the reap, and the ending a
    /// `job_kill` left unsaid - because the exit is one moment and a fixture that has to stand at it
    /// must stand at the same one the thread stands at.
    pub(crate) fn end_the_childs_thread(
        &self,
        sub_id: &str,
        slot: &TaskSlot,
        ran: Result<String, String>,
    ) {
        finish_child_thread(slot, ran, &self.registry);
        self.say_a_stopped_childs_ending(sub_id, slot);
        // The ask is behind this thread now, so a `stopping` row spoken for after this line would be
        // answered by nothing: the door that says it answers it itself. See `EXIT_DOOR_PAST_BIT`.
        slot.say_the_exit_door_has_passed();
    }

    /// The child's thread, for a fresh child and a resumed one alike: the slot, the thread that runs
    /// `run_to_completion`, and the refusal when it cannot start. `restart` is `Some` for a child brought back
    /// after a daemon restart, and is the notice its continued turn opens with.
    fn spawn_child(
        &self,
        sub_id: String,
        prompt: &str,
        spec: &letibot_tools::builtins::task::TaskSpec,
        record: Option<crate::subagent_record::SubagentRecord>,
        restart: Option<String>,
        admit: super::admission::Admit,
    ) -> Result<String, String> {
        // The child's name - the spec's (a fresh spawn's, made unique by `start`), else the one
        // its record would give it (`recorded_slug`'s rule: the worktree branch, then the prompt).
        let slug = spec
            .slug
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| legacy_slug(spec, prompt));
        self.registry.set_slug(&sub_id, &slug);
        let slot = Arc::new(TaskSlot {
            slug: Some(slug),
            objective: Some(super::admission::normalised_objective(prompt)),
            ..TaskSlot::recorded(&self.base.session_id, record)
        });
        let wait = match admit {
            super::admission::Admit::Now(permit) => {
                slot.hold(permit);
                None
            }
            super::admission::Admit::Wait(limits) => {
                slot.mark_queued(true);
                slot.note(QUEUED_NOTE);
                Some(limits)
            }
            super::admission::Admit::Exempt => None,
        };
        self.slots
            .lock()
            .expect("task slots")
            .push((sub_id.clone(), slot.clone()));
        // A child the cap has parked is drawn as QUEUED by every head, from this fact alone: the
        // slot's own note is the daemon's, and a head that had to translate `running` plus a note
        // into "not started yet" would be guessing. The event makes the row and says what it is.
        let model = spec.model.clone().unwrap_or_default();
        if wait.is_some() {
            self.publish_unopened(&sub_id, &slot, prompt, &model, QUEUED_STATE, QUEUED_NOTE);
        }

        let me = self.clone();
        let prompt = prompt.to_string();
        // The child EXISTS from the moment its handle does, and the registry has to say so: a handle is
        // minted and returned before the child's thread opens its session, so a reader in between was answered
        // *no session by that id* about a child that was still booting. Announced before the thread is made.
        self.registry.announce_spawn(&sub_id);
        let announced = SpawnAnnounced {
            registry: self.registry.clone(),
            id: sub_id.clone(),
        };
        // The whole spec, carried through verbatim: the worktree `task_start` arranged, which is the child's
        // workspace and not the parent's tree, and the tree a VM placement copies, which is the caller's word
        // about where the work is and must not be invented here.
        let spec = spec.clone();
        let id = sub_id.clone();
        let spawned = std::thread::Builder::new()
            .name(format!(
                "subagent-{}",
                letibot_sessionlog::registry::short_id(&sub_id)
            ))
            .spawn(move || {
                // Held for this thread's whole life; see the type's doc.
                let _announced = announced;
                if let Some(limits) = wait {
                    let tree = super::admission::tree_key(&me.slots);
                    let got = me.trees.admission.admit_or_wait(tree, limits, || {
                        slot.was_killed() || me.registry.is_stopping()
                    });
                    slot.mark_queued(false);
                    match got {
                        Some(permit) if !slot.was_killed() => slot.hold(permit),
                        _ => {
                            me.publish_an_unopened_ending(&id, &slot, &prompt, &model, QUEUED_STOP);
                            me.end_the_childs_thread(&id, &slot, Err(QUEUED_STOP.into()));
                            slot.mark_exited();
                            return;
                        }
                    }
                }
                let slot2 = slot.clone();
                // The settlement is the function's own now: it happens as the turn ends, because what follows
                // (a host child serving its queue until the hub closes) does not end until the daemon does. The
                // exception is a refusal that returned before the guard existed, whose sentence was dropped.
                let ran = me.run_to_completion(
                    &id,
                    &prompt,
                    &spec,
                    &slot,
                    &mut |n| slot2.note(n),
                    restart.as_deref(),
                );
                // A refusal before the turn never made the row; the turn's own ending claimed its.
                if let Err(why) = &ran {
                    me.publish_an_unopened_ending(&id, &slot, &prompt, &model, why);
                }
                me.end_the_childs_thread(&id, &slot, ran);
                // And this is where the child's thread ends - the fact stopping needs. See
                // [`TaskSlot::exited`]: a child that answered is still alive (it parks and can be
                // asked more), so `stop_all` cannot read "has an answer" as "is gone".
                slot.mark_exited();
            });
        if let Err(e) = spawned {
            // Nothing is running, so say so rather than handing back a handle for a child that was never
            // started. The announcement went with the failed spawn, since a session nothing will ever open is
            // not one that is opening.
            self.slots
                .lock()
                .expect("task slots")
                .retain(|(h, _)| h != &sub_id);
            return Err(format!("the subagent thread could not be started: {e}"));
        }
        Ok(sub_id)
    }

    /// The children a daemon that is gone left behind, brought back: each record is acted on by
    /// `subagent_record::decide`. Mid-task is spawned again under its own id, settled but undelivered is a
    /// slot the parent's watcher delivers, and anything else is marked `abandoned` with its reason.
    fn resume_run(
        &self,
        store: &crate::subagent_record::RunStore,
        run: &letibot_tokencore::store::SubagentRun,
        mut spec: letibot_tools::builtins::task::TaskSpec,
    ) -> Result<(), String> {
        // A record from before names comes back under the name its listing gives it - unique
        // among its parent's children (`recorded_slugs`), not the bare derivation two siblings
        // may share.
        if spec.slug.is_none() {
            let runs = store
                .with(|s| {
                    s.subagent_runs_of(&run.parent_id)
                        .map_err(|e| e.to_string())
                })
                .unwrap_or_default();
            spec.slug = runs
                .iter()
                .zip(crate::subagent_record::recorded_slugs(&runs))
                .find(|(r, _)| r.child_id == run.child_id)
                .map(|(_, slug)| slug);
        }
        let mut row = run.clone();
        row.state = "running".into();
        row.instance = self.registry.instance().to_string();
        row.resumes = run.resumes + 1;
        row.outcome = None;
        // And no cause: the stop this row carried is over, and a `running` row naming who stopped
        // it would be read as that stop still standing by anything looking at the row now.
        row.stopped_by = None;
        store.with(|s| s.put_subagent_run(&row).map_err(|e| e.to_string()))?;
        // A slot left by an earlier life of this handle in this daemon (an exited thread) is
        // replaced, so `task_result` reads the child that is running now.
        self.slots
            .lock()
            .expect("task slots")
            .retain(|(h, s)| h != &run.child_id || !s.has_exited());
        let record = crate::subagent_record::SubagentRecord {
            store: store.clone(),
            child: run.child_id.clone(),
            registry: self.registry.clone(),
            pending: None,
        };
        let notice = crate::subagent_record::child_notice(letibot_sessionlog::registry::now_ms());
        match self.spawn_child(
            run.child_id.clone(),
            &run.prompt,
            &spec,
            Some(record),
            Some(notice),
            self.restore_admit(),
        ) {
            Ok(_) => Ok(()),
            Err(why) => {
                let mut row = row;
                row.state = "abandoned".into();
                row.outcome = Some(why.clone());
                let _ = store.with(|s| s.put_subagent_run(&row).map_err(|e| e.to_string()));
                Err(why)
            }
        }
    }

    fn bring_back_recorded(
        &self,
        mode: letibot_tools::builtins::task::RestoreMode,
    ) -> Vec<letibot_tools::builtins::task::RestartedChild> {
        use crate::subagent_record::{Decision, decide};
        use letibot_tools::builtins::task::{RestartFate, RestartedChild};
        let Some(store) = self.run_store() else {
            return Vec::new();
        };
        let runs = match store.with(|s| {
            s.subagent_runs_of(&self.base.session_id)
                .map_err(|e| e.to_string())
        }) {
            Ok(runs) => runs,
            Err(why) => {
                eprintln!(
                    "  {} · its subagents' records could not be read ({why}); none were resumed",
                    self.base.session_id
                );
                return Vec::new();
            }
        };
        let me = self.registry.instance().to_string();
        let mut out = Vec::new();
        for run in runs {
            let handle = run.child_id.clone();
            let held = self.slot(&handle).is_some() || self.registry.get(&handle).is_some();
            let title = subagent_title(&run.prompt);
            let restamp = |state: &str, resumes: u32, outcome: Option<String>| {
                let mut row = run.clone();
                row.state = state.to_string();
                row.instance = me.clone();
                row.resumes = resumes;
                row.outcome = outcome;
                if let Err(why) =
                    store.with(|s| s.put_subagent_run(&row).map_err(|e| e.to_string()))
                {
                    eprintln!("  {handle} · its record could not be updated ({why})");
                }
            };
            match decide(
                &run,
                &me,
                held,
                writer_running(&store, &run.instance),
                |p| std::path::Path::new(p).is_dir(),
                mode,
            ) {
                Decision::Leave => {}
                Decision::Deliver(status) => {
                    restamp(&run.state, run.resumes, run.outcome.clone());
                    let slot = Arc::new(TaskSlot::new(&self.base.session_id));
                    slot.settle(status);
                    slot.mark_exited();
                    self.slots
                        .lock()
                        .expect("task slots")
                        .push((handle.clone(), slot));
                    out.push(RestartedChild {
                        handle,
                        title,
                        fate: RestartFate::Settled,
                    });
                }
                // A tool's helper caught mid-task: closed, and said to nobody.
                Decision::Retire { why } => {
                    restamp("abandoned", run.resumes, Some(why));
                }
                Decision::Abandon { why } => {
                    restamp("abandoned", run.resumes, Some(why.clone()));
                    out.push(RestartedChild {
                        handle,
                        title,
                        fate: RestartFate::NotResumed { why },
                    });
                }
                Decision::Resume { spec } => {
                    let fate = match self.resume_run(&store, &run, spec) {
                        Ok(()) => RestartFate::Resumed,
                        Err(why) => RestartFate::NotResumed { why },
                    };
                    out.push(RestartedChild {
                        handle,
                        title,
                        fate,
                    });
                }
                Decision::Remind { spec } => {
                    restamp("paused", run.resumes, None);
                    out.push(RestartedChild {
                        handle,
                        title,
                        fate: RestartFate::Reminded {
                            worktree: spec.worktree.as_ref().map(|w| w.path.clone()),
                            branch: spec.worktree.as_ref().map(|w| w.branch.clone()),
                        },
                    });
                }
            }
        }
        out
    }

    /// Load and seat another model's tokenizer for a child: the spawn half of `LocalSwitch::OtherWeights`,
    /// cached by GGUF path so five children on one model load it once. The dialect is resolved against the
    /// vocabulary HERE, because a pairing that does not fit is a fact about the request.
    fn foreign_weights(
        &self,
        gguf: &std::path::Path,
        dialect: crate::dialect::Dialect,
        want_at: &Endpoint,
    ) -> Result<ForeignWeights, String> {
        if !gguf.is_file() {
            return Err(format!(
                "{} serves weights at `{}` (its /props answer), and that is not a \
                 file this box can read. A child tokenizes here and sends ids, so it \
                 needs those weights' GGUF on THIS box — mount or link it at that path \
                 (the first shard of a split model is enough) and spawn again.",
                want_at.authority(),
                gguf.display()
            ));
        }
        let vocab = {
            let mut cache = self
                .foreign_vocabs
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(v) = cache.get(gguf) {
                v.clone()
            } else {
                let v = Arc::new(load_gguf(gguf).map_err(|e| {
                    format!(
                        "loading the vocabulary at `{}`, which {}'s /props named: {e}. \
                         A child tokenizes here and sends ids, so it needs that file on \
                         this box.",
                        gguf.display(),
                        want_at.authority()
                    )
                })?);
                cache.insert(gguf.to_path_buf(), v.clone());
                v
            }
        };
        let wiring = Arc::new(dialect.wiring(self.base.effort.as_deref()));
        // The fit check, with this method's own words for the same reason `start`
        // answers inline. The child's open would run it too; this way the refusal
        // is a spawn answer rather than a child that failed at birth.
        TurnEngine::new(
            vocab.clone(),
            wiring.renderer.clone(),
            wiring.parser.clone(),
            want_at.clone(),
            letibot_backend::BackendCaps::OWN_SERVER,
            "fit-probe",
            serde_json::Value::Null,
        )
        .map_err(|e| {
            format!(
                "the {} dialect does not fit the vocabulary at `{}`: {e}. Every control \
                 token and stop literal must resolve to exactly one vocab entry — a \
                 mismatch is a dialect/weights pairing error, refused now because at \
                 runtime it is silent.",
                dialect.name(),
                gguf.display()
            )
        })?;
        Ok(ForeignWeights {
            vocab,
            wiring,
            dialect,
        })
    }
}

impl letibot_tools::builtins::task::TaskRunner for HarnessTaskRunner {
    /// Start the child and come back: the body runs on its own thread, because a `task` that waited for its
    /// child held every call behind it for the child's whole life, which read as a hang. What is NOT deferred
    /// is a failure to start, since a bad role or an unparseable spec is a fact about the request.
    fn start(
        &self,
        prompt: &str,
        spec: &letibot_tools::builtins::task::TaskSpec,
    ) -> Result<String, String> {
        // The depth cap, refused by NAME rather than by absence: `task` stays seated so the model sees
        // the tool and learns why it cannot use it, since stripping it at the limit is the workaround this tree
        // has paid for once. `depth` is this session's level, so this refuses the spawn that would pass it.
        if let Some(why) = subagent_depth_refusal(self.base.depth, self.base.max_subagent_depth) {
            return Err(why);
        }
        // A name a child that is STILL RUNNING answers to is that child's address, not a label to
        // reuse. `task` with `slug: "night-lubuntu1"` while `night-lubuntu1` runs was the report's
        // first half: it silently became `night-lubuntu1-2`, a second agent on one job, and no
        // answer said so (R519). Refused before anything is admitted or minted.
        if let Some(given) = spec
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && self.running_named(given).is_some()
        {
            return Err(letibot_tools::builtins::task::a_running_child_has_that_name(given));
        }
        let admit = self.admit_spawn(prompt)?;
        // The id is minted here rather than inside the body - it is what this call returns
        // and the body has not run yet - and it is minted UNIQUELY, which is the half that
        // was missing. See [`mint_sub_id`] for the three-children-one-id defect.
        let sub_id = mint_sub_id(&self.registry, &self.base.session_id, |id| {
            self.slots
                .lock()
                .expect("task slots")
                .iter()
                .any(|(h, _)| h == id)
        });
        // The role is checked here, the door every spawn takes (`task_start`, a resume, the queue's
        // reviewers): an unknown role, or one this seat's profile forbids, would otherwise report
        // "started" from a thread. The list is `crate::profiles::reach`, the one `task` describes.
        let role = spec.role.as_str();
        let profile = {
            let name = if role.is_empty() { "coder" } else { role };
            let table = crate::profiles::table(&self.base);
            let reach = crate::profiles::reach(&self.base, &table);
            reach.may_start(name)?;
            // And the SEAT its file names: a profile that names a seat this build has not is a
            // refusal here, where nothing has started yet, rather than a thread that dies after the
            // row said `started`.
            let profile = crate::profiles::resolve(&table, name)?;
            Seat::parse(profile.seat())?;
            profile
        };
        // R509: the door this spawn would land on, asked the same question a turn is. A refusal about
        // MONEY is not something the child can do anything about - four spawns on a spent `glm` key
        // died of `429 (1113)` in one morning - so the spawn is moved to the same model on a sibling
        // door that can pay, or refused HERE with the words, before a thread exists to fail in.
        let relocated = self.relocate_a_spawn(spec, &profile)?;
        // Recorded before the thread exists, so a daemon that dies while this child is opening knows it had
        // one. And the child's name, unique among this session's children: the caller's slug, else the
        // derivation, suffixed when a sibling answers to it. A worktree child keeps its branch's name.
        let mut spec = spec.clone();
        if let Some((spelling, _)) = &relocated {
            // The one thing the thread resolves is the NAME, so it is given the moved one: one
            // resolution, one answer, and no second guess between the answer and the child.
            spec.model = Some(spelling.clone());
        }
        let own_branch = spec.worktree.as_ref().is_some_and(|w| !w.main_tree);
        if own_branch {
            if spec.slug.is_none() {
                spec.slug = Some(legacy_slug(&spec, prompt));
            }
        } else {
            let taken: Vec<String> = self
                .children()
                .into_iter()
                .filter(|c| c.own)
                .filter_map(|c| c.slug)
                .collect();
            spec.slug = Some(letibot_tools::builtins::task::child_slug(
                spec.slug.as_deref(),
                prompt,
                |s| taken.iter().any(|t| t == s),
            ));
        }
        let record = self.record_start(&sub_id, prompt, &spec);
        let handle = self.spawn_child(sub_id, prompt, &spec, record, None, admit)?;
        // The sentence the spawn's answer carries, set before the handle is handed back: the caller
        // (`task`, `task_start`) reads it in the line right after this returns.
        if let Some((_, said)) = relocated
            && let Some(slot) = self.slot(&handle)
        {
            slot.set_spawn_note(said);
        }
        Ok(handle)
    }

    /// Bring back the children a daemon that is gone left mid-task - see
    /// `crate::subagent_record` and [`HarnessTaskRunner::bring_back_recorded`].
    fn resume_recorded(
        &self,
        mode: letibot_tools::builtins::task::RestoreMode,
    ) -> Vec<letibot_tools::builtins::task::RestartedChild> {
        self.bring_back_recorded(mode)
    }

    /// Every child this session has that is still working, announced on its own hub as the spawn
    /// announces one - see [`letibot_tools::builtins::task::TaskRunner::announce_children`].
    ///
    /// Read from the RECORD and not from this daemon's slots, because the child that needs this is
    /// the one nothing here spawned: a row this daemon wrote is `subagent_record::decide`'s
    /// `Leave`, so no thread runs to say the child is there, and `Leave` says nothing to anybody.
    /// A child the open RESUMES is announced twice - here, and by its own spawn thread a moment
    /// later - which the hub folds into one row (`SubagentView::said` merges a row by its id).
    fn announce_children(&self) -> usize {
        let Some(store) = self.run_store() else {
            return 0;
        };
        let runs = store
            .with(|s| {
                s.subagent_runs_of(&self.base.session_id)
                    .map_err(|e| e.to_string())
            })
            .unwrap_or_default();
        let Some(hub) = self.registry.get(&self.base.session_id) else {
            return 0;
        };
        let slugs = crate::subagent_record::recorded_slugs(&runs);
        let roles = crate::subagent_record::recorded_roles(&runs);
        let mut said = 0;
        for ((run, slug), role) in runs.iter().zip(slugs).zip(roles) {
            // A tool's helper is not the model's child, and a child whose row has ended is not
            // working again: its ending was said when it happened, and an open is not news of it.
            if run.state != "running" || crate::subagent_record::is_helper(run) {
                continue;
            }
            hub.publish(SessionEvent::Subagent {
                subagent_id: run.child_id.clone(),
                state: "running".to_string(),
                // The subtask it was given and the words that name it. The said line is NOT one of
                // them - a field an event leaves empty is a field it does not say
                // (`say_a_childs_turn`'s rule) - so a row that already holds one keeps it.
                prompt: String::new(),
                role,
                task: run.prompt.clone(),
                model: crate::subagent_record::RecordedSpec::from_json(&run.spec_json)
                    .ok()
                    .and_then(|s| s.model)
                    .unwrap_or_default(),
                answer: None,
                slug,
            });
            said += 1;
        }
        said
    }

    /// `task_resume`: bring back ONE child a daemon that is gone left unfinished - and the
    /// door the automatic restore goes through too ([`HarnessTaskRunner::resume_run`]). The
    /// rule for what may come back is `crate::subagent_record::resumable`.
    fn resume(&self, handle: &str) -> Result<String, String> {
        let Some(store) = self.run_store() else {
            return Err(format!(
                "this session has no store, so it holds no record of `{handle}`. Nothing was \
                 spawned."
            ));
        };
        let run = store
            .with(|s| s.subagent_run(handle).map_err(|e| e.to_string()))?
            .filter(|r| r.parent_id == self.base.session_id)
            .ok_or_else(|| match self.unrecorded_child(handle) {
                // A child whose record was never written cannot be resumed, and it says so: the spawn's own
                // description is what a resume is given, and that is the missing row. The refusal names the two
                // things still there rather than calling the child a stranger.
                Some(child) => format!(
                    "`{handle}` is one of this session's children, and there is no record of it to \
                     resume from: {}, so the subtask it was given and the placement it worked in \
                     were never written down. Nothing was spawned. Its session `{handle}` and its \
                     work in `{}` are still there — `transcript` with session=\"{handle}\" reads \
                     what it did.",
                    crate::subagent_record::no_record_cause(child.why),
                    child.workspace_root
                ),
                None => format!(
                    "this session started no subagent `{handle}` that the store remembers; \
                     `task_result` with no `task` lists the ones it did. Nothing was spawned."
                ),
            })?;
        let held = self
            .slot(handle)
            .is_some_and(|s| !s.has_exited() && !s.is_parked())
            || self.registry.get(handle).is_some();
        let spec = crate::subagent_record::resumable(
            &run,
            self.registry.instance(),
            held,
            writer_running(&store, &run.instance),
            |p| std::path::Path::new(p).is_dir(),
        )?;
        self.resume_run(&store, &run, spec)?;
        // Delivery and the `task_result` call are `task_resume`'s `next`, said once there.
        Ok(format!(
            "`{handle}` is resumed in its own session — the same conversation{}, role and model — \
             and its turn continues with a restart notice.",
            run_place(&run)
        ))
    }

    /// A child of this session reopened on its stored session under its own id: the transcript is
    /// resumed and its turn continues with a restart notice. Only a child this session parented and
    /// nothing holds now.
    fn reopen(
        &self,
        handle: &str,
        prompt: &str,
        spec: &letibot_tools::builtins::task::TaskSpec,
    ) -> Result<String, String> {
        let held = self
            .slot(handle)
            .is_some_and(|s| !s.has_exited() && !s.is_parked());
        let stored = self
            .registry
            .resumable(handle)
            .filter(|_| !held)
            .ok_or_else(|| {
                format!("`{handle}` is open or not in the store, so it was not reopened")
            })?;
        if stored.parent_session_id.as_deref() != Some(self.base.session_id.as_str()) {
            return Err(format!(
                "`{handle}` is not a child of `{}`, so it was not reopened",
                self.base.session_id
            ));
        }
        // A child that never wrote its first turn has no transcript to continue; reopening it
        // would fail at open with `not found: transcript <handle>#t0`, so let the caller start fresh.
        let no_transcript = match self.run_store() {
            Some(store) => store
                .with(|s| {
                    let Some(row) = s.session(handle).map_err(|e| e.to_string())? else {
                        return Ok(true);
                    };
                    let present = row.items > 0
                        && row.transcript_id.as_deref().is_some_and(|tid| {
                            s.transcript_prefix_id(tid).ok().flatten().is_some()
                        });
                    Ok(!present)
                })
                .unwrap_or(false),
            None => stored.items == 0,
        };
        if no_transcript {
            return Err(format!(
                "`{handle}` has no stored transcript (`{handle}#t0` is missing), so there is \
                 nothing to reopen on its stored session"
            ));
        }
        self.slots
            .lock()
            .expect("task slots")
            .retain(|(h, s)| h != handle || !s.has_exited());
        let notice = crate::subagent_record::child_notice(letibot_sessionlog::registry::now_ms());
        let admit = self.forced_admit();
        self.spawn_child(handle.to_string(), prompt, spec, None, Some(notice), admit)
    }

    /// Arrange the tree, then start the child: the worktree is created BEFORE the spawn, and a path that
    /// already exists is refused by name and without spawning. The default is never the main tree, which
    /// takes the explicit argument, and the branch is never pushed because a merge queue lands it.
    fn start_worktree(
        &self,
        prompt: &str,
        spec: &letibot_tools::builtins::task::TaskSpec,
        worktree: &letibot_tools::builtins::task::WorktreeSpec,
    ) -> Result<letibot_tools::builtins::task::WorktreeHandle, String> {
        use letibot_tools::builtins::task::{
            WorktreeHandle, WorktreePlacement, slug_from_prompt, worktree_branch, worktree_path,
        };
        // The depth cap, refused by name before any tree is arranged - the same
        // check [`Self::start`] makes, done here first so a child that cannot be
        // spawned does not get a worktree created for it.
        if let Some(why) = subagent_depth_refusal(self.base.depth, self.base.max_subagent_depth) {
            return Err(why);
        }
        // The duplicate rule and a refusing cap, before a tree is cut for a child that would not start.
        // The place taken here is dropped; `start` takes its own.
        drop(self.admit_spawn(prompt)?);
        // The directory the git work runs in: the repository the caller named, or the
        // session root. A root that is in no repository (a session a level above its repos) is
        // refused by name with the repositories it can see, so the next call can name one.
        let root = self.base.workspace.display().to_string();
        // A tree the caller NAMED is the door a parent briefing work in ANOTHER repository uses:
        // the child opens there, not in the parent's project. A named path that is already there
        // is a checkout and nothing is created; one that is not is a worktree of `repo`.
        let named = worktree.path.as_deref().map(|p| match p.starts_with('/') {
            true => p.to_string(),
            false => format!("{root}/{p}"),
        });
        let existing = named
            .as_deref()
            .filter(|at| std::fs::symlink_metadata(at).is_ok());
        if let Some(at) = existing
            && let Err(e) = git_in(at, &["rev-parse", "--show-toplevel"])
        {
            return Err(format!(
                "`{at}` is there and is not a git checkout ({e}), so a child cannot work in \
                 it. Nothing was arranged and nothing was spawned. Name a checkout, or a path \
                 that is not there yet with `repo` and `branch` to have one cut."
            ));
        }
        let workspace = match (existing, worktree.repo.as_deref()) {
            (Some(_), _) => String::new(),
            (None, Some(r)) if r.starts_with('/') => r.to_string(),
            (None, Some(r)) => format!("{root}/{r}"),
            (None, None) => root.clone(),
        };
        if existing.is_none() && git_in(&workspace, &["rev-parse", "--show-toplevel"]).is_err() {
            let repos = repos_under(std::path::Path::new(&root), 3);
            return Err(match &worktree.repo {
                Some(r) => format!(
                    "`{r}` is not in a git repository, so no worktree can be cut there. Nothing \
                     was arranged and nothing was spawned.{}",
                    name_repos(&root, &repos)
                ),
                None => format!(
                    "the session root `{root}` is in no git repository, so there is nothing to \
                     cut a worktree from. Name the repository with `repo`.{} Nothing was \
                     arranged and nothing was spawned.",
                    name_repos(&root, &repos)
                ),
            });
        }
        let slug = if worktree.slug.is_empty() {
            slug_from_prompt(prompt)
        } else {
            worktree.slug.clone()
        };

        let placement = if let Some(at) = existing {
            // A checkout the caller named: its own branch and HEAD, and nothing created. It is a
            // placement and not a `main_tree` request, though it carries that flag for the one
            // thing the flag means downstream - the child does not own its branch, so there is
            // nothing of its own to land.
            let branch = git_in(at, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map_err(|e| format!("the branch of `{at}` could not be read: {e}"))?;
            let base_sha = git_in(at, &["rev-parse", "HEAD"])
                .map_err(|e| format!("the HEAD of `{at}` could not be read: {e}"))?;
            WorktreePlacement {
                path: at.to_string(),
                branch,
                base_sha,
                main_tree: true,
            }
        } else if worktree.main_tree {
            // The exception: the child works in the main checkout. No tree is
            // arranged; the placement is the main tree's own path, branch and HEAD.
            let branch = git_in(&workspace, &["rev-parse", "--abbrev-ref", "HEAD"])
                .map_err(|e| format!("the main tree's branch could not be read: {e}"))?;
            let base_sha = git_in(&workspace, &["rev-parse", "HEAD"])
                .map_err(|e| format!("the main tree's HEAD could not be read: {e}"))?;
            WorktreePlacement {
                path: workspace.clone(),
                branch,
                base_sha,
                main_tree: true,
            }
        } else {
            // The default: a fresh worktree, arranged before the child is spawned - at the path
            // the caller named when it named one, else where the repository keeps its worktrees.
            let path = named
                .clone()
                .unwrap_or_else(|| worktree_path(&workspace, &slug));
            let branch = worktree
                .branch
                .clone()
                .filter(|b| !b.trim().is_empty())
                .unwrap_or_else(|| worktree_branch(&slug));
            // The refusal of an existing path, by name and without spawning anything: the tool pre-checks it
            // and the runner re-checks it, because the runner is what creates the path and a check the creator
            // does not make is a check that can be raced.
            if std::fs::symlink_metadata(&path).is_ok() {
                return Err(format!(
                    "`{path}` already exists, so a fresh worktree cannot be created there. \
                     Nothing was arranged and nothing was spawned. Use a different `slug`, \
                     or `main_tree: true` to work in the main checkout (the exception)."
                ));
            }
            // The base SHA, resolved before the branch is cut so the answer names the commit the
            // branch actually starts from. The default is the repository's queue target, not the
            // HEAD of whatever checkout happens to be open; `head` and a ref are opt-ins.
            let repo = crate::mergequeue::git::repo_of_worktree(std::path::Path::new(&workspace))
                .unwrap_or_else(|| std::path::PathBuf::from(&workspace));
            let cut = crate::mergequeue::base::resolve(
                &repo,
                std::path::Path::new(&workspace),
                worktree.base.as_deref(),
            )?;
            let base_sha = cut.sha;
            let base_from = cut.from;
            // The worktree, created before the child is spawned. A failure here is
            // a spawn that fails, named - never a child run in the parent's tree and
            // called placed.
            git_in(
                &workspace,
                &["worktree", "add", &path, "-b", &branch, &base_sha],
            )
            .map_err(|e| {
                format!(
                    "the worktree could not be created at `{path}`: {e}. Nothing was \
                     spawned. The base was `{base_from}` ({base_sha}) and the branch would have \
                     been `{branch}`.{}",
                    leftover_hint(&workspace, &branch, &e)
                )
            })?;
            // The package's `.env` files travel with the tree. They are untracked, so
            // `git worktree add` leaves them behind and every command the child runs would start
            // without the project's variables. A file git does not ignore is added to the new
            // worktree's exclude, so a carried credential is never a commit.
            let (carried, said) = letibot_tools::dotenv::carry::into_worktree(
                &[
                    std::path::PathBuf::from(&root),
                    std::path::PathBuf::from(&workspace),
                ],
                std::path::Path::new(&path),
            );
            for why in said {
                self.say_here(WORKTREE_DOTENV, format!("`{path}`: {why}"));
            }
            if !carried.is_empty() {
                // Names only: a carried file's values are its own business.
                self.say_here(
                    WORKTREE_DOTENV,
                    format!(
                        "carried {} into `{path}`; they are git-ignored there and their values \
                         are masked in a tool's output",
                        carried.join(", ")
                    ),
                );
            }
            // No file is written into the tree: the build cache is shared through the child's environment. Writing
            // `.cargo/config.toml` hidden in a git exclude that git does not read inside a
            // worktree would show `?? .cargo/` in every worktree and a child's `git add -A` would commit it.
            WorktreePlacement {
                path,
                branch,
                base_sha,
                main_tree: false,
            }
        };

        // The placement rides the spec into the spawn, so the child's workspace is
        // the worktree (see `run_to_completion`), and the handle the tool returns names
        // the path, branch and base SHA the child was put in.
        let mut spec = spec.clone();
        spec.worktree = Some(placement.clone());
        // The child is named after its worktree: the slug the branch was cut from, which is
        // the name `task_start`'s answer and the branch both already say.
        spec.slug = Some(slug.clone());
        let handle = self.start(prompt, &spec)?;
        // And the two facts the enqueue will need are kept, now that both exist: the handle is minted by
        // `start` and the placement and the ask are in hand here, so this is the only moment at which which
        // child, which branch and what was asked can be recorded together.
        if let Some(record) = PlacedChild::of(&handle, prompt, &placement) {
            self.placed.lock().expect("placed children").push(record);
        }
        Ok(WorktreeHandle { handle, placement })
    }

    /// The `job_kill` tool's door, where nobody named a cause. Whoever holds this runner is the one
    /// asking, so the child's own parent records a parent's stop; a stop that reaches a child through
    /// a runner that is NOT its parent is that session's act on a child BELOW its line -
    /// `ancestor:<handle>` - and only when the child really is below it.
    ///
    /// The relation is WALKED, not assumed. The slot list is the whole tree's, so a child can name
    /// its own parent, and a sibling can name a sibling; filing either as an ancestor was a false
    /// sentence a reader cannot check (and a FINAL one, so a sibling's mistake refused a resume of a
    /// child nobody above it had stopped). Anything that is not below the caller is refused here
    /// rather than written down: whose stop it was is not a thing to guess.
    fn kill(&self, handle: &str) -> Result<String, String> {
        let me = &self.base.session_id;
        // The cause is chosen under the lock and used OUTSIDE it: `kill_by` takes the same table
        // itself, and a `std::sync::Mutex` held across that is a deadlock, not a wait (measured:
        // `restart_restore::a_child_whose_record_was_never_written_is_still_listed_and_readable`
        // hung on a child with no slot at all).
        let by = {
            let slots = self.slots.lock().expect("task slots");
            match slots.iter().find(|(h, _)| h == handle) {
                Some((_, slot)) if &slot.owner == me => StopBy::Parent,
                Some((_, slot)) => {
                    if below(&slots, &slot.owner, me) {
                        StopBy::Ancestor(me.clone())
                    } else {
                        return Err(format!(
                            "`{handle}` was not stopped: it is not below `{me}` in this tree, so \
                             stopping it is not this session's act. Only the session that started \
                             a child, or one above it, may stop it. Nothing was stopped."
                        ));
                    }
                }
                // No slot for it: the "nothing is running" refusal is `kill_by`'s, which knows how
                // to tell a recorded child with no thread from a handle that is not a child at all.
                None => StopBy::Parent,
            }
        };
        self.kill_by(handle, by)
    }

    /// Stop a subagent by interrupting the turn it is running: the child spends its life inside `submit`, and
    /// the door that reaches a running turn is its own steering, addressed at the child's hub. The answer
    /// decides the return, because a tool may not report a state change the daemon refused.
    ///
    /// `by` is WHO stands at the door, and the child's row keeps the word - which is the whole reason
    /// this is not simply `kill`: a `killed` row with no cause reads as a person's stop, and the
    /// daemon closing the session a child ran under is not one.
    fn kill_by(&self, handle: &str, by: StopBy) -> Result<String, String> {
        let slot = self
            .slots
            .lock()
            .expect("task slots")
            .iter()
            .find(|(h, _)| h == handle)
            .map(|(_, s)| s.clone());
        let Some(slot) = slot else {
            // A child this session HAS, with nothing running it: its record was never written, so there is no
            // slot and nothing to interrupt. Saying *no subagent in this session* about a child `task_result`
            // lists is the contradiction this arm removes.
            return Err(match self.unrecorded_child(handle) {
                Some(child) => format!(
                    "nothing is running `{handle}`: this daemon holds no turn of it, and {}. \
                     Nothing was stopped.",
                    crate::subagent_record::no_record_cause(child.why)
                ),
                None => format!(
                    "no subagent `{handle}` in this session; `task_result` with no argument \
                     lists the ones there are"
                ),
            });
        };
        if slot.is_queued() {
            slot.kill(&by);
            // And what was said to it goes with it: a child that never started never reads its
            // messages, and a row left open would be delivered to nothing for ever.
            let dropped = self.drop_the_messages_of_a_child_that_never_started(handle);
            return Ok(format!(
                "`{handle}` was queued for a `[subagents]` place and had not started, so it is \
                 taken out of the queue. Nothing of it ran.{}",
                dropped_with_it(dropped)
            ));
        }
        // A child still opening has no hub yet: the mark is the stop, read by the spawn once it
        // registers. The registry is read again after the mark, so one side always sees the other.
        let hub = match self.registry.get(handle) {
            Some(hub) => Some(hub),
            None => {
                let opening = self.registry.opening(handle);
                if opening {
                    slot.kill(&by);
                }
                match self.registry.get(handle) {
                    Some(hub) => Some(hub),
                    None if opening => {
                        let dropped = self.drop_the_messages_of_a_child_that_never_started(handle);
                        // The pane's row says `stopping` from here, not `opening`: the copy, the
                        // boot and the checkout's send are being torn down NOW, and a reader who
                        // was told `running` could only wait for a thing already over (R519).
                        self.publish_stopping(handle, &slot);
                        return Ok(format!(
                            "{}{}",
                            stopped_while_opening(handle),
                            dropped_with_it(dropped)
                        ));
                    }
                    None => None,
                }
            }
        };
        let Some(hub) = hub else {
            return Err(format!(
                "`{handle}` has already settled, or its session is gone, so there is no \
                 turn left to interrupt. Nothing was stopped."
            ));
        };
        let f = hub.submit(
            letibot_sessionlog::hub::DAEMON_SUBMITTER,
            by.interrupt_id(&letibot_sessionlog::registry::short_id(handle)),
            0,
            letibot_sessionlog::CommandKind::Interrupt {
                reason: by.stop_words(),
                // The cause travels WITH the interrupt, so the child knows who stopped it without
                // reading its own slot (a race: the mark lands after the daemon said yes) or its own
                // id (which names no door), and so does a child this daemon has no slot for.
                by: crate::stop_cause::from_stop_by(by.clone()),
            },
        );
        match &f {
            letibot_sessionlog::ServerFrame::Accepted { .. } => {
                // Marked only once the daemon said yes: the flag is what makes `task_result` say *stopped* rather
                // than *answered*, so setting it for a refused interrupt would make a running child look settled.
                // The child may still settle before this line, which with the acceptance reads as the stop it is.
                slot.kill(&by);
                // A child already blocked in its hold reads the mark only when it looks again.
                hub.wake_its_own_reader();
                // And every reader of its row: the turn is stopping, not running, from this line.
                self.publish_stopping(handle, &slot);
                Ok(format!(
                    "the daemon accepted the interrupt for `{handle}`, so its turn stops at its \
                     next boundary. A subagent is stopped by interrupting its turn, not by \
                     reaping a process, so there is no cgroup and no pid to report. \
                     `task_result` on it now says it was stopped rather than answered."
                ))
            }
            other => Err(format!(
                "{} did NOT stop `{handle}`: the daemon refused the interrupt and \
                 answered {other:?}. Nothing was stopped — do not read this as a stop, and the \
                 same spelling will reach the same answer.",
                by.refuser()
            )),
        }
    }

    /// Say something to a session that is still working. The door is a session's own hub and is not
    /// parent-shaped, so `handle` may name any live session, a child or a peer. A running turn hears it at
    /// its next boundary and one between turns has a turn started. Durable first, wake second.
    fn send(&self, handle: &str, text: &str) -> Result<String, String> {
        // A session that does not exist is the refusal; a peer is not. A PARKED child is brought back
        // first, because a message is the next prompt that reopens it. A thread that has ended takes no wake,
        // and that is checked before the submit, so nothing was sent when the refusal says so.
        let live = self.registry.get(handle);
        let own_thread = live
            .as_ref()
            .is_none_or(|h| h.owner() == letibot_sessionlog::hub::Owner::OwnThread);
        // A child of this session whose thread ended or whose daemon restarted is still in the
        // store, and a message reopens it there as it reopens a parked one.
        let stored_child = live.is_none() && self.stored_child_of_mine(handle);
        if own_thread
            && !stored_child
            && self
                .slot(handle)
                .is_some_and(|s| s.has_exited() && !s.is_parked())
        {
            return Err(format!(
                "`{handle}`'s own thread has ended, so nothing would read a message queued for \
                 it: a subagent between turns is reached by starting a turn for it, and this one \
                 has no thread left to start. Nothing was sent. `task_result` reads what it \
                 answered, and a new subagent is how to say something more."
            ));
        }
        let slot = self.slot(handle);
        let reopened =
            live.is_none() && (slot.as_ref().is_some_and(|s| s.is_parked()) || stored_child);
        // A child still starting has a slot and no session yet - queued for a place, or opening its
        // placement - and nothing can be queued on a session that does not exist. The message is KEPT
        // instead: an intent in the store, read after the child's brief when it starts.
        if let Some(slot) = slot
            .as_ref()
            .filter(|_| !reopened && live.is_none() && !stored_child)
            .filter(|s| !s.has_exited())
            .cloned()
        {
            return self.keep_a_message_for_a_child_not_open(handle, text, slot);
        }
        // Which of the two deliveries this is, read before the submit, and it is the same reading the rest
        // of this uses: `Hub::turn_in_flight`, not the round's status flag. Reading the round's made this
        // door say *it was between turns* about a child mid-tool-call, which is two doors for one child
        // giving two answers.
        let running = live.as_ref().is_some_and(|h| h.turn_in_flight());
        // The caps, BEFORE a parked child is reopened and before anything is written: a turn that ended
        // gave its running place back, so a message that starts a turn of it now is another RUNNING
        // child in a tree whose places the cap has sold out. A full tree either says so or takes the
        // message as one waiting for a place; a child reopened into a full tree is a live session that
        // was never admitted.
        let place = self.place_for_a_message(handle, slot.clone(), reopened, running)?;
        // No place yet: the row is written, so the message is KEPT, and a waiter delivers it and starts
        // the child's turn when a place frees. A parked child is reopened THEN, not now.
        let held = match place {
            MessagePlace::Waits(mut waiting) => {
                waiting.intent = self.put_message_intent(handle, text);
                return self.say_it_when_a_place_frees(handle, text, waiting);
            }
            // A place this message took, given back if the delivery below fails: see
            // [`PlaceForTheTurn`]. Nothing holds it until the turn is certain to start.
            MessagePlace::Now(held) => held,
        };
        let hub = match reopened {
            true => Some(self.reopen_parked(handle)?),
            false => live,
        };
        let Some(hub) = hub else {
            return Err(format!(
                "no session `{handle}` is live in this daemon, so there is nothing to say it to: \
                 a message is delivered to a session's own queue, and a session that has closed \
                 has no queue left. Nothing was sent. A message may name any live session — a \
                 subagent this session started, or a peer — and `task_result` with no argument \
                 lists the subagents this session still holds."
            ));
        };
        // Durable first: the intent row is what a restart delivers if this queue is lost with the daemon.
        let intent = self.put_message_intent(handle, text);
        let f = hub.submit(
            letibot_sessionlog::hub::DAEMON_SUBMITTER,
            format!(
                "task_message-{}",
                letibot_sessionlog::registry::short_id(handle)
            ),
            0,
            letibot_sessionlog::CommandKind::Message {
                from: self.base.session_id.clone(),
                text: text.to_string(),
                intent,
            },
        );
        match &f {
            letibot_sessionlog::ServerFrame::Accepted { .. } => {
                // Wake second: `submit` queued the message and rang the bell, which is the wrong
                // reader for a child, so the wake is sent as well. It answers whether the session is
                // still there, and gives a reader parked on the condvar a look.
                let woken = hub.wake_its_own_reader();
                // False is no delivery from this queue: the hub is closed, and no turn will be started
                // for the message here. What was kept is still kept - the intent is in the store, and
                // the child reads it when its session next opens - so this is *not yet*, not *lost*.
                if !woken {
                    return Err(format!(
                        "`task_message` reached `{handle}`'s queue and then its session went \
                         away: the hub is closed, so no turn will be started for it here. The message \
                         is KEPT in the store, and the child reads it when its session next opens (a \
                         resume or a reopen) - do not read this as a correction delivered yet; \
                         `task_result` reads what the child answered."
                    ));
                }
                // The turn is going to start, so the place stays with the child: from here the
                // child's own settlement is what gives it back.
                held.delivered();
                if reopened {
                    return Ok(format!(
                        "`{handle}` was told, as `{}`: it had been idle long enough to be parked \
                         (its session was kept in the store and its thread released), so it has \
                         been reopened and a turn started for the message — it hears this now, \
                         and its answer is on its own log.",
                        self.base.session_id
                    ));
                }
                if running {
                    return Ok(format!(
                        "`{handle}` was told, as `{}`: its turn is running, so it hears this at \
                         its next round boundary and keeps working.",
                        self.base.session_id
                    ));
                }
                Ok(format!(
                    "`{handle}` was told, as `{}`: it was between turns, so the message is on \
                     its queue and a turn has been started for it — it hears this now, and its \
                     answer is what `task_result` reads.",
                    self.base.session_id
                ))
            }
            // The same rule `kill` follows, and for the same reason: a tool may not report a
            // state change the daemon refused.
            other => Err(format!(
                "`task_message` did NOT reach `{handle}`: the daemon answered {other:?}. \
                 Nothing was sent."
            )),
        }
    }

    /// Move a live child onto another model: `/models` typed AT the child, from the parent's seat.
    /// The name is resolved on this thread before anything is queued, through the same function the
    /// daemon's own `/models` door uses and the same providers file (`None` is the box's, which is
    /// what the child's own answer reads), so a word this box cannot answer to, a word two doors
    /// serve and a door with no key behind it each come back with `/models`'s own fix and the
    /// child's queue never saw the attempt. What travels is the LINE, and the child answers it as
    /// itself (`ChildCommand::Models`, on the thread that owns its harness). The MOMENT the parent
    /// chose rides on that line as the card's own word, so the child answers it at exactly the
    /// boundary a person would have chosen from the card - and the answer says which one it took.
    fn set_model(
        &self,
        handle: &str,
        model: &str,
        when: letibot_tools::builtins::task::ModelWhen,
    ) -> Result<String, String> {
        use letibot_tools::builtins::task::ModelWhen;
        // WHICH child first, and nothing else until that is settled: the resolution below stores a
        // pasted key, so a handle that names nobody must fail before a credential is written.
        let Some(slot) = self.slot(handle) else {
            return Err(match self.unrecorded_child(handle) {
                Some(child) => format!(
                    "nothing is running `{handle}`: this daemon holds no turn of it, and {}. A \
                     model is moved by the session that answers with it, and there is none. \
                     Nothing was queued and the model has not moved.",
                    crate::subagent_record::no_record_cause(child.why)
                ),
                None => format!(
                    "no subagent `{handle}` in this session, so there is no model of it to move; \
                     `task_result` with no argument lists the ones there are. Nothing was queued."
                ),
            });
        };
        // The child's model belongs to the session that started it. `task_result` reads the whole
        // tree on purpose; moving a model is the other direction, and goes to the parent — the same
        // rule `kill` keeps for the same reason.
        if slot.owner != self.base.session_id {
            return Err(format!(
                "`{handle}` was started by `{}` and not by this session, so its model is not \
                 this one to move: a child answers on the model its own parent chose. Nothing was \
                 queued.",
                slot.owner
            ));
        }
        // A thread that has ended takes no line: there is no reader for it, and a queue no thread
        // drains is a switch that looks made and is not. A PARKED child is that case exactly — its
        // session is in the store and its thread is gone, and what reopens it is a message.
        if slot.has_exited() && !slot.is_parked() {
            return Err(format!(
                "`{handle}`'s own thread has ended, so nothing would read a model queued for it. \
                 Nothing was queued, and no model was written for a session that is not there. \
                 `task_result` reads what it answered; a new subagent is how to say something more."
            ));
        }
        let Some(hub) = self.registry.get(handle) else {
            return Err(if slot.is_parked() {
                format!(
                    "`{handle}` is parked — its session is in the store and its thread is gone — \
                     so there is no queue to leave a model on. Nothing was queued. `task_message` \
                     reopens it and starts a turn; move the model then, or name the model on the \
                     spawn of the child you start next."
                )
            } else {
                format!(
                    "`{handle}` has not opened its session yet — it is queued for a `[subagents]` \
                     place or opening its placement — so there is nothing to tell. Nothing was \
                     queued. Which model it STARTS on is the spawn's `model:`; once it is running, \
                     this moves it."
                )
            });
        };
        // The name, now that a reader exists. Parsed as the line it will become, so the grammar the
        // tool accepts is `/models`'s grammar and not a second one: a provider, `provider/model`, a
        // model this fleet declares, and the same `--key` and moment words.
        let line = format!("models {} {}", model.trim(), when.word());
        // The parsed moment is named apart: it decides the WORD on the line the child reads, while
        // the parameter decides the sentence the parent is answered with. The two spell the same
        // moment for all four - a word the parent named is a word the child's line carries.
        let (provider, want, key, parsed_when, subagents) = match crate::slash::Slash::parse(&line)
        {
            crate::slash::Slash::ModelsSet {
                provider,
                model,
                key,
                when,
                subagents,
            } => (provider, model, key, when, subagents),
            // `models` with no name is the listing. Answered at the child it prints a card the
            // parent asked for and cannot read, so the ask is refused rather than forwarded.
            crate::slash::Slash::Models => {
                return Err(format!(
                    "`task_model` needs the model to move `{handle}` to: `model` is the word \
                     `/models NAME` takes, and a bare `models` is the listing. Nothing was queued; \
                     `/models` at the child lists what it can answer on."
                ));
            }
            other => {
                return Err(format!(
                    "`{model}` is not a model `/models` takes (`{other:?}` is what the line read \
                     as). Nothing was queued at `{handle}`, and its model has not moved."
                ));
            }
        };
        if subagents {
            return Err(format!(
                "`--subagents` is the scope of a session's OWN children, and `{handle}` is a \
                 child, not a parent of the model being chosen: name the model here to move this \
                 one, or type `/models NAME --subagents` at the session whose children you mean. \
                 Nothing was queued."
            ));
        }
        if matches!(parsed_when, crate::slash::ModelsWhen::Ask) {
            // Nothing is interpolated into this one, so it is a string and not a `format!`: the
            // sentence is the same whatever the call named, because the call named nothing.
            return Err(
                "`when` asks a person which moment to take, and a tool call has no person in \
                 front of it: name one (`turn-end`, `next-round`, `now`, `on-compaction`) or leave \
                 the word off and the child takes it at the end of its turn. Nothing was queued."
                    .to_string(),
            );
        }
        // The same resolution the daemon's own door runs, with the SESSION's providers file - the
        // one the child's answer will read, since a child inherits that file with its config. Two
        // files here would be two doors: the parent's refusal would name a door the child cannot
        // see, or take a name the child's own `/models` would have refused. A refusal here is
        // `/models`'s refusal, fix line included.
        // Claude Code first, since the resolver reads `claude` as the metered API. The child's own
        // `/models` checks the seat it has; this checks what the parent can see of it.
        let claude = match want.as_deref() {
            Some(m) => crate::claude_engine::Choice::parse(&format!("{provider}/{m}")),
            None => crate::claude_engine::Choice::parse(&provider),
        };
        if let Some(choice) = &claude {
            let point = self.point();
            let seat = crate::claude_engine::Seat {
                depth: self.base.depth + 1,
                narrowed: false,
                here: matches!(
                    self.base.placement,
                    letibot_tools::builtins::task::Placement::Host
                ) && self.base.vm_attach.is_none(),
                point: point.name,
            };
            if let Some(why) = crate::claude_engine::seat_refusal(seat) {
                return Err(format!(
                    "`{handle}` was not moved to `{}`: {why}. Nothing was queued.",
                    choice.name()
                ));
            }
        }
        let (target, notes) = match &claude {
            Some(choice) => (choice.name(), Vec::new()),
            None => match crate::slash::models_request(
                &provider,
                want.as_deref(),
                key.as_deref(),
                false,
                self.base.providers_file.as_deref(),
            ) {
                Ok(crate::slash::ModelsRequest::Conversation(choice, notes)) => {
                    (choice.target(), notes)
                }
                Ok(crate::slash::ModelsRequest::Subagents { .. }) => unreachable!(
                    "`models_request` answers the subagents scope only when it is asked for, and \
                     the arm above refuses that word before this call"
                ),
                Err(why) => return Err(why.join("\n")),
            },
        };
        // The moment the parent named rides into the line AS ITS WORD, the turn's end included. A
        // bare line is not a quieter way of saying the same thing: a line with no moment is what a
        // stalled round cuts for as `now` would (R421, `hub_io::plain_switch`), so a parent that
        // named the turn's end and left the word off was telling the child one thing and handing it
        // a line that another door reads as the other. `Unasked` is the only moment with no word.
        let queued = match parsed_when.word() {
            "" => format!("models {target}"),
            w => format!("models {target} {w}"),
        };
        // Whether a turn is in flight is read BEFORE the submit, which is the same reading `send`
        // uses: it says what the child will do with the line, and the queue itself cannot.
        let running = hub.turn_in_flight();
        // The daemon's own hand at the door, the parent named in the identity — exactly how a
        // session forwards its choice to its children (`Harness::tell_the_children`), so the child
        // sees one kind of line from either direction.
        if !hub.submit_daemon(
            format!("agent:{}", self.base.session_id),
            "task_model",
            letibot_sessionlog::CommandKind::Slash { line: queued },
        ) {
            return Err(format!(
                "`task_model` did NOT reach `{handle}`: its queue is closed, so no turn will read \
                 the line. Nothing was moved — do not read this as a switch, and the child is \
                 still answering on the model it was on."
            ));
        }
        // The clock the line went in at: this answer is a fact about a queue, and a queue is a
        // thing that happens at a time - parked or not. The DAEMON renders it: the tools crate has
        // no zone, and a head re-renders a time it is given rather than a word it is not.
        let now = letibot_sessionlog::registry::now_ms();
        let at = letibot_provider::usage_poll::clock(now, now, super::usage::local_offset_s(now));
        let mut said = if !running {
            // No turn in flight: the idle loop reads the line now, and the moment named is behind
            // them. Said plainly - a hedged sentence here read as a switch that might not happen.
            format!(
                "`{handle}` was told to answer on `{target}` (queued {at}): it was between turns, so \
                 its idle loop reads the line now and its next turn answers on `{target}`."
            )
        } else {
            // What it answers on until this one lands: a moment is only true against the model being
            // left, and the call named the moment to change it.
            let wiring = self.registry.wiring(handle);
            let old = if wiring.model.is_empty() {
                "the model it opened on".to_string()
            } else {
                wiring.model
            };
            match when {
                ModelWhen::TurnEnd => format!(
                    "`{handle}` was told to answer on `{target}` at the END of the turn it is in \
                     (queued {at}): its remaining rounds run on `{old}`, and its next turn answers \
                     on `{target}`."
                ),
                ModelWhen::NextRound => format!(
                    "`{handle}` was told to answer on `{target}` at its next round boundary \
                     (queued {at}): the round in flight finishes as it started, on `{old}`."
                ),
                ModelWhen::Now => format!(
                    "`{handle}` was told to answer on `{target}` NOW (queued {at}): the call in \
                     flight is cancelled and its round restarts on `{target}`."
                ),
                ModelWhen::OnCompaction => format!(
                    "`{handle}` was told to answer on `{target}` when its NEXT FOLD lands \
                     (queued {at}): until one does it answers on `{old}`, and the model it is on \
                     writes that summary."
                ),
            }
        };
        for note in notes {
            said.push_str(&format!(" {note}"));
        }
        Ok(said)
    }

    /// What the child answers on, read where the CHILD's harness writes it: the wiring row is the
    /// model its turns go to now, `model_taken` the switch that put it there and the moment it was
    /// taken at, the pending settings row the switch it has been told of and has not taken.
    fn child_model(&self, handle: &str) -> Option<letibot_tools::builtins::task::ChildModel> {
        use letibot_tools::builtins::task::{ChildModel, LandedModel, WaitingModel};
        let model = self.registry.wiring(handle).model;
        if model.is_empty() {
            return None;
        }
        let taken = self.registry.model_taken(handle).map(|t| LandedModel {
            model: t.model,
            when: t.when,
            at: letibot_provider::usage_poll::clock(
                t.at_ms,
                letibot_sessionlog::registry::now_ms(),
                super::usage::local_offset_s(t.at_ms),
            ),
        });
        let waiting = self
            .registry
            .settings(handle)
            .into_iter()
            .find(|r| r.key == letibot_sessionlog::protocol::MODELS_PENDING_KEY)
            .map(|r| WaitingModel {
                model: r.value,
                when: r.choices.first().cloned().unwrap_or_default(),
            });
        Some(ChildModel {
            model,
            taken,
            waiting,
        })
    }

    /// Where the child has got to, which is two facts: the SLOT is the record of its first turn, and the
    /// READING is its present, taken when asked. A child that answered and parked, one running a second turn
    /// and one wedged mid-call all read the same slot, so the reading is attached rather than settled in.
    fn collect(
        &self,
        handle: &str,
        timeout: std::time::Duration,
    ) -> letibot_tools::builtins::task::TaskStatus {
        use letibot_tools::builtins::task::TaskStatus;
        let slot = self.slot(handle);
        let Some(slot) = slot else {
            return TaskStatus::Unknown;
        };
        let status = {
            let g = slot.state.lock().expect("task slot");
            let (g, _) = slot
                .settled
                .wait_timeout_while(g, timeout, |s| matches!(s, TaskStatus::Running { .. }))
                .expect("task slot");
            g.clone()
        };
        let status = match self.live_reading(handle, &status, &slot) {
            None => status,
            Some(child) => match status {
                TaskStatus::Running { note, .. } => TaskStatus::Running {
                    note,
                    child: Some(child),
                },
                TaskStatus::Done { answer, .. } => TaskStatus::Done {
                    // The last word, not the first: a child that answered again after the slot settled said something newer.
                    // A worker turn moves the slot; the record covers a daemon restarted with a stale slot.
                    answer: slot
                        .newest_again()
                        .or_else(|| self.a_later_answer(handle))
                        .unwrap_or(answer),
                    child: Some(child),
                },
                other => other,
            },
        };
        // A body the slot has handed to a reader is not gone: the child's RECORD keeps the answer
        // every lifetime of this handle reads, so a second reader is answered from there rather
        // than from the sentence the slot holds.
        match slot.handed_over() {
            true => self.answer_from_the_record(handle, status),
            false => status,
        }
    }

    /// Where a child has got to, for a reader: `collect`, and for a child a restart left without a slot, what
    /// its record says. No slot is not "never started here", since `task_result` lists such a child and
    /// `task_resume` refuses it by name. The watcher keeps `collect`'s `Unknown`, because a record is not news.
    fn look(
        &self,
        handle: &str,
        timeout: std::time::Duration,
    ) -> letibot_tools::builtins::task::TaskStatus {
        if self.slot(handle).is_some() {
            return self.collect(handle, timeout);
        }
        match self.record_of(handle) {
            Some(run) => crate::subagent_record::recorded_status(&run, self.registry.instance()),
            // No record: its own session is the witness. A spawn whose row the store refused still opened a
            // session, and that session is the only thing left saying this child existed, so the sentence it
            // gets now says which of the two it is rather than calling it a stranger.
            None => match self.unrecorded_child(handle) {
                Some(child) => crate::subagent_record::a_child_with_no_record(&child),
                None => letibot_tools::builtins::task::TaskStatus::Unknown,
            },
        }
    }

    /// A child's settlement was read (`task_result` handed it over, or `digest` read its part reader), so its
    /// record is marked delivered and a restart does not announce it again. Only this session's own children
    /// are marked.
    fn consumed(&self, handle: &str) {
        // The body is not owed any more, so the slot stops holding it: this reader has the text
        // and the child's own session keeps it. Here rather than at the settlement, because until
        // somebody reads it a `task_result` may still be handed it.
        release_delivered(&self.slots.lock().expect("task slots"), handle);
        let Some(store) = self.run_store() else {
            return;
        };
        let me = self.base.session_id.clone();
        if let Err(why) =
            store.with(
                |s| match s.subagent_run(handle).map_err(|e| e.to_string())? {
                    Some(run) if run.parent_id == me => {
                        s.deliver_subagent_run(handle).map_err(|e| e.to_string())
                    }
                    _ => Ok(()),
                },
            )
        {
            eprintln!(
                "  {handle} · that its answer was read was not recorded ({why}); a restart may \
                 hand it over again"
            );
        }
    }

    /// Whether this child has no record, and how far it got: asked BY HANDLE, because that is the question
    /// `task_result` has when a model names a child the LIST does not carry.
    fn lost(&self, handle: &str) -> Option<letibot_tools::builtins::task::LostChild> {
        self.unrecorded_child(handle)
            .as_ref()
            .map(crate::subagent_record::how_far)
    }

    fn queued(&self, handle: &str) -> bool {
        self.slot(handle).is_some_and(|s| s.is_queued())
    }

    /// R509: the sentence a spawn's answer adds when the door it asked for could not pay and the
    /// child was started on a sibling door of the same vendor. Read off the slot, which `start` wrote
    /// before it handed the handle back.
    fn moved_at_spawn(&self, handle: &str) -> Option<String> {
        self.slot(handle)?.spawn_note()
    }

    /// R511: the doors this box can answer on, read from the providers file at the call - a door the
    /// operator appended under a running daemon is here, which is the point of asking rather than
    /// writing a list into the prompt at open.
    fn doors(&self) -> Vec<letibot_tools::builtins::task::DoorOffer> {
        letibot_provider::doors::seated(self.base.providers_file.as_deref())
            .into_iter()
            .map(|d| letibot_tools::builtins::task::DoorOffer {
                name: d.name,
                model: d.model,
            })
            .collect()
    }

    /// R511: what a child of this session runs on when nobody names a model - the operator's choice
    /// for this session's subagents, the tree's `[subagents] model`, else the model this session is
    /// answering on.
    fn children_default(&self) -> Option<String> {
        self.subagent_choice
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .or_else(|| {
                self.spawn_leticode_now()
                    .spawn_model("subagent")
                    .map(str::to_string)
            })
            .or_else(|| {
                // The model this session is RUNNING on, which is what a child inherits when nobody
                // names one and the tree says nothing either.
                self.live_model
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                    .map(|pc| match pc.model {
                        Some(m) => format!("{}/{m}", pc.name),
                        None => pc.name,
                    })
            })
    }

    fn started(&self) -> Vec<String> {
        self.slots
            .lock()
            .expect("task slots")
            .iter()
            .map(|(h, _)| h.clone())
            .collect()
    }

    /// The session that started this one, if any: the upward edge of the tree `children` is the downward edge
    /// of, and the answer to `task_message {"task": "parent"}`. One field, because `base` IS that session's
    /// config, so no registry lookup and no store read. `None` is the top of a tree, not an unknown.
    fn parent(&self) -> Option<String> {
        self.base.parent_session_id.clone()
    }

    /// Whether this child has been told to stop and has not ended yet: the reading `task_result`
    /// owes a reader instead of *running* (R519).
    fn stopping(&self, handle: &str) -> bool {
        self.slot(handle).is_some_and(|s| s.stopping())
    }

    /// The handle of a RUNNING child of this session that answers to `slug`, when one is. `start`
    /// refuses the spawn on it rather than deriving `<slug>-2`: a caller that named a child it is
    /// already running meant to reach THAT child (R519).
    fn running_named(&self, slug: &str) -> Option<String> {
        let me = self.base.session_id.as_str();
        self.slots
            .lock()
            .expect("task slots")
            .iter()
            .find(|(_, s)| {
                s.owner == me
                    && s.slug.as_deref() == Some(slug)
                    && !s.has_exited()
                    && matches!(
                        *s.state.lock().unwrap_or_else(|e| e.into_inner()),
                        letibot_tools::builtins::task::TaskStatus::Running { .. }
                    )
            })
            .map(|(handle, _)| handle.clone())
    }

    /// Every child a handle or a name may resolve to: the tree's slots with each one's name and whether THIS
    /// session started it, then this session's recorded children a restart left without a slot, which
    /// `task_resume` may still be given by name. A slot with no name is named from its record.
    fn children(&self) -> Vec<letibot_tools::builtins::task::ChildName> {
        use letibot_tools::builtins::task::ChildName;
        let me = self.base.session_id.as_str();
        let mut out: Vec<ChildName> = self
            .slots
            .lock()
            .expect("task slots")
            .iter()
            .map(|(h, s)| ChildName {
                handle: h.clone(),
                slug: s.slug.clone(),
                own: s.owner == me,
                lost: None,
            })
            .collect();
        let runs = self
            .run_store()
            .and_then(|store| {
                store
                    .with(|s| s.subagent_runs_of(me).map_err(|e| e.to_string()))
                    .ok()
            })
            .unwrap_or_default();
        // Names unique among this session's children (`recorded_slugs`): twelve records from
        // before names all derived `you-are-reading-part`, and a name twelve children answer to
        // resolves to none of them.
        let slugs = crate::subagent_record::recorded_slugs(&runs);
        for (run, slug) in runs.into_iter().zip(slugs) {
            match out.iter_mut().find(|c| c.handle == run.child_id) {
                Some(c) if c.slug.is_none() => c.slug = Some(slug),
                Some(_) => {}
                // A tool's helper is not listed from its record - it was never the model's
                // child (`TaskSpec::helper`), and twelve `digest` readers listed after a restart
                // were twelve rows the model had never heard of.
                None if crate::subagent_record::is_helper(&run) => {}
                None => out.push(ChildName {
                    handle: run.child_id,
                    slug: Some(slug),
                    own: true,
                    lost: None,
                }),
            }
        }
        // And the children whose record was never written, whose spawn row the store refused: the record is
        // what this list was built from, so such a child was absent. Its own session is the witness, and it
        // says how far it got.
        for child in self.unrecorded_children() {
            if out.iter().any(|c| c.handle == child.id) {
                continue;
            }
            let lost = crate::subagent_record::how_far(&child);
            out.push(ChildName {
                handle: child.id,
                // No name: a child with no record was never given one that anything wrote
                // down - its session's `title` is the first line of its brief, not a slug - so it
                // answers to its handle, which is what the model was handed when it started it.
                slug: None,
                own: true,
                lost: Some(lost),
            });
        }
        out
    }

    /// The process tables of the children THIS session started that are still here — the same
    /// predicate as [`stoppable_children`], because "still here" is the one question that decides
    /// whether a child's jobs are anything to read: a child whose thread ended took them with it.
    /// A slot with no table yet (still opening, or a backend that starts no processes) is skipped
    /// rather than drawn as a child holding nothing.
    fn child_hosts(&self) -> Vec<letibot_tools::builtins::task::ChildHost> {
        use letibot_tools::builtins::task::ChildHost;
        let me = self.base.session_id.as_str();
        self.slots
            .lock()
            .expect("task slots")
            .iter()
            .filter(|(_, slot)| slot.owner == me && !slot.has_exited())
            .filter_map(|(handle, slot)| {
                Some(ChildHost {
                    // The name the parent calls this child by, with its handle beside it: the handle
                    // is what `task_result` takes, so the listing names the child in words the
                    // parent can act on.
                    label: letibot_tools::builtins::task::subagent_label(
                        slot.slug.as_deref(),
                        handle,
                    ),
                    host: slot.processes()?,
                    // The end its own record holds, when the child is over: a job cut off by the
                    // daemon's stop leaves a `running` row under a child that has finished, and
                    // the parent's table must read the child's end, not that stale row.
                    ended: self
                        .record_of(handle)
                        .map(|r| r.state)
                        .filter(|s| !s.is_empty() && s != "running"),
                })
            })
            .collect()
    }

    /// The child has finished, so its branch goes to be landed, and the row needs the ask, the placement and
    /// the store, which the tool layer has none of. Two callers, one act: the child's own settlement, and
    /// `task_result` on a `Done`. A plain `task` or main-checkout child answers `NoBranch`; no store is a refusal.
    fn finished(&self, handle: &str) -> Result<letibot_tools::builtins::task::Finished, String> {
        use letibot_tools::builtins::task::Finished;
        match self.enqueue_entry(handle)?.row {
            Some(entry) => Ok(Finished::Queued {
                id: entry.id,
                branch: entry.branch,
            }),
            None => Ok(Finished::NoBranch {
                why: format!(
                    "`{handle}` left no branch of its own to land — it was not a `task_start` \
                     child of this session, or it worked in the main checkout"
                ),
            }),
        }
    }

    /// Stop every child this session still owns: the downward edge. A session being stopped stops its
    /// children first, so nothing computes for nobody. Which children is `stoppable_children`'s, pure; here it
    /// is the delivery, one `kill` per handle, and each child stops its own. Not a restart policy.
    ///
    /// `by` is the door's own cause and it OVERRIDES the owner test `kill` would make: these are
    /// children of this session, but the daemon closing the session is not this session stopping them.
    fn stop_all(&self, by: StopBy) -> Vec<(String, Result<String, String>)> {
        let mine = stoppable_children(
            &self.slots.lock().expect("task slots"),
            &self.base.session_id,
        );
        mine.into_iter()
            .map(|handle| {
                let said = self.kill_by(&handle, by.clone());
                (handle, said)
            })
            .collect()
    }

    /// Wait until every subagent in this tree has left its own thread: the fourth edge, and the one a SIGSEGV
    /// at exit asked for. A child's thread is detached, so nothing can join it, and `exit()` finalizes a
    /// `libllama` a live child may still be in. The whole tree's slots, and the deadline is the caller's.
    fn live_children(&self) -> usize {
        stoppable_children(
            &self.slots.lock().expect("task slots"),
            &self.base.session_id,
        )
        .len()
    }

    fn unsettled_children(&self) -> usize {
        unsettled_children(
            &self.slots.lock().expect("task slots"),
            &self.base.session_id,
        )
        .len()
    }

    fn wait_for_children(&self, timeout: std::time::Duration) -> bool {
        let slots: Vec<Arc<TaskSlot>> = self
            .slots
            .lock()
            .expect("task slots")
            .iter()
            .map(|(_, s)| s.clone())
            .collect();
        let began = std::time::Instant::now();
        let mut all = true;
        for slot in slots {
            if !slot.wait_until_exited(timeout.saturating_sub(began.elapsed())) {
                all = false;
            }
        }
        all
    }
}

/// Which of a session's slots are children IT may stop: the ownership filter, on its own so it is asserted
/// without a harness. Two facts: owned by this session, since the slot list is the TREE's and stopping is the
/// other direction, and not exited, since an answered child is alive and a gone one has no reader left.
pub(crate) fn unsettled_children(slots: &[(String, Arc<TaskSlot>)], me: &str) -> Vec<String> {
    slots
        .iter()
        .filter(|(_, slot)| {
            slot.owner == me
                && !slot.has_exited()
                && matches!(
                    *slot.state.lock().unwrap_or_else(|e| e.into_inner()),
                    letibot_tools::builtins::task::TaskStatus::Running { .. }
                )
        })
        .map(|(handle, _)| handle.clone())
        .collect()
}

pub(crate) fn stoppable_children(slots: &[(String, Arc<TaskSlot>)], me: &str) -> Vec<String> {
    slots
        .iter()
        .filter(|(_, slot)| slot.owner == me && !slot.has_exited())
        .map(|(handle, _)| handle.clone())
        .collect()
}

/// Whether `start` is below `me` in this tree: the walk up the ownership edges, one level per
/// session, because a slot names only the session that started it. `false` for a sibling, for the
/// caller's own parent, and for anything the list does not reach - which is what makes `kill` refuse
/// instead of recording an act that did not happen.
///
/// The hop cap is a guard against a table that was written wrong, not a real tree's depth: a cycle
/// here would otherwise hang the daemon's worker.
pub(crate) fn below(slots: &[(String, Arc<TaskSlot>)], start: &str, me: &str) -> bool {
    let mut cur = start.to_string();
    for _ in 0..64 {
        if cur == me {
            return true;
        }
        match slots.iter().find(|(h, _)| h == &cur) {
            Some((_, slot)) => cur = slot.owner.clone(),
            // A root, or a session this tree never held: nothing above it is in the list.
            None => return false,
        }
    }
    false
}

/// Where a subagent's ask goes: the tree's ROOT, and the answers that settle it. One function, because which
/// session receives the card and which sink can settle it are one fact, and separating them posts a card on
/// a queue whose only listener cannot answer. The root is read off the watcher set, not walked for.
pub(crate) fn subagent_ask_target(
    registry: &letibot_sessionlog::registry::Registry,
    tree: Option<&crate::jobwatch::JobWatchers>,
    parent: &str,
    answers: Option<&Arc<crate::answers::Answers>>,
) -> (String, Option<crate::answers::HeadAdjudicator>) {
    let root = tree
        .map(|w| w.tree_root().to_string())
        .unwrap_or_else(|| parent.to_string());
    let head = match (registry.get(&root), answers) {
        (Some(hub), Some(answers)) => {
            Some(crate::answers::HeadAdjudicator::new(hub, answers.clone()))
        }
        _ => None,
    };
    (root, head)
}

impl HarnessTaskRunner {
    /// Say on the parent's hub that this child is winding down. Every other field is left empty - the
    /// event's own rule is that a field it does not carry is *not said* - so the row this lands on
    /// keeps the name, the task and the model it already had, and only its state moves (R519).
    pub(crate) fn publish_stopping(&self, handle: &str, slot: &TaskSlot) {
        let Some(hub) = self.registry.get(&self.base.session_id) else {
            return;
        };
        // Spoken for before it is said: a thread that ends in the next microsecond has to see that a
        // `stopping` row exists, or its last word is this one and the row hangs. Cleared by every
        // terminal publish, and taken at the thread's exit by [`Self::say_a_stopped_childs_ending`].
        slot.say_stopping_row();
        // That exit is what answers the row - unless the thread is already gone. A child whose turn
        // ended and parked is store-only with its thread ended (`mark_parked` then `mark_exited`, the
        // same thread), and `job_kill` on it reaches a session that is still here and a thread that is
        // not: nothing would ever answer a `stopping` row, which is the row that hangs. So the ending
        // is said here instead. `mark_exited` is a thread's LAST act, after its own exit door, so this
        // test and that door cannot both speak for one child.
        if slot.has_exited() || slot.the_exit_door_has_passed() {
            self.say_a_stopped_childs_ending(handle, slot);
            return;
        }
        hub.publish(SessionEvent::Subagent {
            subagent_id: handle.to_string(),
            state: STOPPING_STATE.to_string(),
            prompt: String::new(),
            role: String::new(),
            task: String::new(),
            model: String::new(),
            answer: None,
            slug: slot.slug.clone().unwrap_or_default(),
        });
        // And the same test after it: the child's own terminal word clears the bit this door set, and
        // the thread's exit takes it, so a thread that ended in THAT window read no row to answer and
        // the row just published is a word nothing takes back. This door answers it - re-armed, so
        // the take below is its own - which is what keeps a killed child's row off `stopping` for
        // ever.
        if slot.has_exited() || slot.the_exit_door_has_passed() {
            slot.say_stopping_row();
            self.say_a_stopped_childs_ending(handle, slot);
        }
    }

    /// The answer a slot no longer holds, read from the child's record. A child the store never
    /// wrote keeps the sentence the slot carries, which names the session that does hold the text.
    fn answer_from_the_record(
        &self,
        handle: &str,
        status: letibot_tools::builtins::task::TaskStatus,
    ) -> letibot_tools::builtins::task::TaskStatus {
        use letibot_tools::builtins::task::TaskStatus;
        let TaskStatus::Done { answer, child } = status else {
            return status;
        };
        let kept = self
            .record_of(handle)
            .map(|run| crate::subagent_record::recorded_status(&run, self.registry.instance()));
        match kept {
            Some(TaskStatus::Done { answer: kept, .. }) if !kept.is_empty() => TaskStatus::Done {
                answer: kept,
                child,
            },
            _ => TaskStatus::Done { answer, child },
        }
    }

    /// The child's LAST word, when this daemon's slot is not where it is: a turn the worker ran
    /// writes the record, and a `task_result` that finds no later answer in the slot must read it
    /// rather than hand the parent the first answer under the name of its last.
    fn a_later_answer(&self, handle: &str) -> Option<String> {
        self.record_of(handle)?.later_answer
    }

    /// This session's record of one of its children, and nothing for a child of another session: the
    /// store is the whole daemon's and the upward edge is what makes an answer this session's to read.
    fn record_of(&self, handle: &str) -> Option<letibot_tokencore::store::SubagentRun> {
        let me = self.base.session_id.clone();
        self.run_store()
            .and_then(|store| {
                store
                    .with(|s| s.subagent_run(handle).map_err(|e| e.to_string()))
                    .ok()
            })
            .flatten()
            .filter(|r| r.parent_id == me)
    }

    /// The session whose point a child named by `owner` takes in place of its parent's: that
    /// session, when it is open in this daemon at a point it hands down
    /// ([`hands_its_point_down`]). Any other, or a session not open here, is `None`: the parent's.
    pub(super) fn inherited_point_of(
        &self,
        owner: Option<&str>,
    ) -> Option<(String, letibot_tools::mode::Mode)> {
        let owner = owner?;
        let point = self.trees.point_of(owner)?;
        hands_its_point_down(point).then(|| (owner.to_string(), point))
    }

    /// A runner with only the ENQUEUE half wired: the seam the end-to-end test needs, since the struct is
    /// private and its one builder needs a vocabulary, a live host and a gate while the enqueue reads four
    /// facts. `#[cfg(test)]`, so a test reaches it without widening the type.
    #[cfg(test)]
    pub(crate) fn for_enqueue(
        parts: &Parts,
        base: Config,
        registry: Arc<letibot_sessionlog::registry::Registry>,
        placed: Vec<PlacedChild>,
    ) -> Self {
        let point = base.mode;
        // The opening choice, as the real builder seeds it: a spawn through this constructor
        // would read the model `base` says, and from the one place every spawn reads.
        let opening = base.provider.clone();
        // And the session's own choice for its subagents, off the row a restarted daemon reads: a
        // fixture that seeds one goes through the same path the real open does.
        let seeded_choice = base
            .store_at()
            .and_then(|at| at.open().ok())
            .and_then(|s| s.subagent_model(&base.session_id).ok())
            .flatten();
        Self {
            vocab: parts.vocab.clone(),
            wiring: parts.wiring.clone(),
            mode_store: parts.mode_store.clone(),
            registry,
            base,
            tasks: parts.tasks.clone(),
            skills: parts.skills.clone(),
            lsp: parts.lsp.clone(),
            child_boards: parts.child_boards.clone(),
            reviews: parts.reviews.clone(),
            claude: parts.claude.clone(),
            slots: parts.tree_slots.clone().unwrap_or_default(),
            trees: parts.trees.clone(),
            // The three cells a SPAWN reads and an enqueue never does: a tree's watcher set,
            // the head's answers, and the daemon's server window. A test that starts no child
            // has nothing to put in them, and `None` is what a root session starts with.
            tree_watch: Arc::new(std::sync::Mutex::new(None)),
            head_answers: Arc::new(std::sync::Mutex::new(None)),
            // And the fourth - whose shadow a child's cards go to - which is the Parts' for this
            // session: `None` when the fixture's box has `[shadow]` off.
            tree_shadow: parts.tree_shadow.clone(),
            // No spawn runs through this constructor, so no foreign vocabulary is
            // ever loaded through it: an empty cache is the honest start.
            foreign_vocabs: Default::default(),
            local_window: Arc::new(std::sync::Mutex::new(Some(None))),
            point: Arc::new(std::sync::Mutex::new(point)),
            placed: Arc::new(std::sync::Mutex::new(placed)),
            merge_store: Arc::new(std::sync::Mutex::new(None)),
            // No spawn runs through this constructor, so nothing ever asks what a child would
            // inherit: an empty slot is the same answer a session with no layers gives.
            plugin_slot: Default::default(),
            live_model: Arc::new(std::sync::Mutex::new(opening)),
            // The session's own choice for its subagents, read off the row here so a fixture that
            // seeds one spawns on it exactly as a restarted daemon would.
            subagent_choice: Arc::new(std::sync::Mutex::new(seeded_choice)),
            // Nothing read yet: the first spawn reads the files and fills this.
            spawn_files: Default::default(),
            // And the daemon's hub list: a test that starts no child needs no other session's.
            hubs: parts.hubs.clone(),
            provider_troubles: parts.provider_troubles.clone(),
            // No spawn runs through this constructor, so no child's estate is ever settled
            // here: `None` is `settle_estate`'s *there is nobody to hand it to*.
            heir: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// What the daemon can see about one child RIGHT NOW, or `None` when it has nothing to report: a handle
    /// it holds no session for, or a child whose thread has ended. `turn_started` is the slot's own record;
    /// `sessions::child_reading` ORs it with the hub's, so `task_result` and the plan-check cannot disagree.
    fn live_reading(
        &self,
        handle: &str,
        status: &letibot_tools::builtins::task::TaskStatus,
        slot: &TaskSlot,
    ) -> Option<letibot_tools::builtins::todo::RunningChild> {
        if slot.has_exited() {
            return None;
        }
        // No session, no reading: a child this daemon has not adopted yet is still opening, and
        // *nothing to say about it* is the honest answer rather than *nothing is happening*.
        self.registry.get(handle)?;
        // A WAITING child's `Running` is not a turn: its turn ended and it is blocked on a job it
        // started, so the reading must say *between turns* rather than claim one is in flight.
        let turn_started = matches!(
            status,
            letibot_tools::builtins::task::TaskStatus::Running { .. }
        ) && !slot.waiting_on_a_job();
        Some(crate::sessions::child_reading(
            &self.registry,
            handle,
            turn_started,
            letibot_sessionlog::registry::now_ms(),
        ))
    }

    /// This session's point, as it stands now - see the field.
    fn point(&self) -> letibot_tools::mode::Mode {
        *self.point.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The seat an unplaced child of this session takes `[seat] default` as: headless, unless this
    /// session runs at `allow-all` with nothing confining it on this box - then the child sits where
    /// its parent sits, under the same person's eyes, and the default places a person's seat on the
    /// host. `pub(super)` so the test in `tests/seat_inherits` reads the rule apart from the machine.
    ///
    /// **The operator's standing decision: *"allow-all must reach children: no VM, no asks."*** A
    /// child always inherited the POINT; what it did not inherit was WHERE it runs. An allow-all
    /// session's unplaced child went to the default's VM all the same (MEASURED 2026-11-29: the
    /// test read `Firecode` where it now reads `Host`), and a VM child that needs a file on this box
    /// asks for it with a `host` card - so an allow-all session's child put cards to the operator
    /// (`ls`/`tail` of `~/Library/Logs/letibot`, from `beacon-survives-a-rebuilt-binary`).
    ///
    /// Only a parent that is itself unconfined HERE: a VM's `allow-all` is a statement about its
    /// guest, and must not lift a child onto this box.
    pub(super) fn seat_of_an_unplaced_child(&self) -> crate::seat_default::Seat {
        use letibot_tools::mode::Mode;
        let point = self.point();
        let at_allow_all = point == Mode::ALLOW_ALL || point == Mode::ALLOW_ALL_HERE;
        if at_allow_all && !self.base.placement.is_vm() {
            crate::seat_default::Seat::Interactive
        } else {
            crate::seat_default::Seat::Headless
        }
    }

    /// The child has finished: enqueue its branch and say so where a person is looking. Infallible from the
    /// child's side, because a queue that could not be reached must not turn a finished subagent into a failed
    /// one; unprompted, because a queue nothing announces is one nobody watches. The `QueueMoved` is broadcast.
    pub(crate) fn enqueue_finished(&self, sub_id: &str) {
        match self.enqueue_entry(sub_id) {
            // Only what is news: a second finish of one child, whose row is already in line, says
            // nothing - and this is called after every parked child's later turns as well.
            Ok(enqueued) if enqueued.news => {
                let Some(entry) = enqueued.row else {
                    return;
                };
                // The pane's move, for every session - see the doc above for why this one is
                // broadcast and the sentence below is not.
                self.registry
                    .broadcast(letibot_sessionlog::SessionEvent::QueueMoved {
                        queue: "review".into(),
                        id: entry.id.clone(),
                        to: entry.state.as_str().into(),
                        why: entry.evidence.clone(),
                    });
                // The person's sentence, for this conversation only.
                if let Some(hub) = self.registry.get(&self.base.session_id) {
                    hub.warn(
                        "merge_queued",
                        format!(
                            "`{}` is in the review queue as `{}` — a reviewer judges its head \
                             against the brief the child was given; once approved, the merge queue \
                             rebases it onto `{}`'s tip, runs the gate and lands it.",
                            entry.branch, entry.id, entry.target
                        ),
                    );
                }
            }
            // The ordinary case for a plain `task`, and it says nothing. A child that works
            // in the parent's own tree leaves no branch to land, and a line per such child would
            // be noise on every `task` call there is.
            Ok(_) => {}
            Err(why) => {
                if let Some(hub) = self.registry.get(&self.base.session_id) {
                    hub.warn(
                        "merge_not_queued",
                        format!(
                            "the branch of `{sub_id}` was NOT enqueued: {why} Its worktree \
                             and branch are untouched — nothing has been deleted — but nothing \
                             will land it until it is enqueued."
                        ),
                    );
                }
            }
        }
    }

    /// The write, and a store that will not open is a refusal rather than a silent drop: the half of
    /// `finished` that does the work, on its own so the trait method and the enqueue's own notice can have
    /// different shapes of one answer. A `row` of `None` is no branch of its own to land, which is not a failure.
    fn enqueue_entry(&self, handle: &str) -> Result<crate::mergequeue::review::Enqueued, String> {
        let Some(child) = self
            .placed
            .lock()
            .expect("placed children")
            .iter()
            .find(|c| c.handle == handle)
            .cloned()
        else {
            return Ok(crate::mergequeue::review::Enqueued {
                row: None,
                news: false,
            });
        };
        let Some(at) = self.base.store_at() else {
            return Err(format!(
                "this daemon has no `--store`, and the queues live in the session store — so \
                 there is nowhere to put `{}` up for review. The branch is still in `{}`, and \
                 nothing is lost; a daemon started with `--store` will serve it when the child is \
                 enqueued again.",
                child.placement.branch, child.placement.path
            ));
        };
        let now_ms = (crate::config::now_ns() / 1_000_000) as u64;
        let mut cell = self.merge_store.lock().expect("merge store");
        if cell.is_none() {
            *cell = Some(
                at.open_existing()
                    .map_err(|e| format!("the session store at {}: {e}", at.display()))?,
            );
        }
        let store = cell.as_ref().expect("just opened");
        // The row, built by the queue's own function - the repository the worktree is in,
        // the project's target (decision 12), and the head as it is now.
        crate::mergequeue::review::enqueue_finished(
            store,
            handle,
            &child.brief,
            &child.placement,
            &crate::mergequeue::settings::for_repository,
            now_ms,
        )
    }

    /// A tree with nothing in it is nobody's deliverable: a child that ended without answering leaves a worktree nothing reaps.
    /// [`git::retire_if_empty`] is the rule: a commit over base or a dirty tree is kept, only the empty clean tree goes.
    pub(crate) fn retire_an_empty_tree(&self, handle: &str) {
        // A stop during an orderly shutdown is the daemon's ending and not the child's: its row
        // stays `running` and the next daemon resumes it INTO this tree (see `subagent_record`'s
        // `settled`), so an empty tree here is the one a resumed child has not written into yet.
        // The same rule `finish_child_thread` keeps for a failed child.
        if self.registry.is_stopping() {
            return;
        }
        let Some(child) = self
            .placed
            .lock()
            .expect("placed children")
            .iter()
            .find(|c| c.handle == handle)
            .cloned()
        else {
            return;
        };
        if child.placement.main_tree {
            return;
        }
        let tree = std::path::Path::new(&child.placement.path);
        let Some(repo) = crate::mergequeue::git::repo_of_worktree(tree) else {
            return;
        };
        let _ = crate::mergequeue::git::retire_if_empty(
            &repo,
            &child.placement.base_sha,
            &child.placement.branch,
            Some(&child.placement.path),
            // The failed child's own writer row names this daemon: only a process cwd keeps it.
            None,
            &letibot_tools::lifecycle::autoarchive::Here::this_process(),
        );
    }

    /// Where the child's tools run, and the tree a VM copies - the two answers a `task`
    /// gives before anything is minted or opened. `pub(super)` so the test in `tests/seat_inherits`
    /// reaches it, as `watch_step` and `step_guard` reach the desk's.
    pub(super) fn child_placement(
        &self,
        spec: &letibot_tools::builtins::task::TaskSpec,
    ) -> Result<(letibot_tools::builtins::task::Placement, Option<PathBuf>), String> {
        use letibot_tools::builtins::task::Placement;
        // A VM is booted on a copy of this session's workspace by the child's own `open`, and a boot that
        // fails is a spawn that fails, named. A child of a remote session runs on the same host unless it asks
        // for another placement, since `host` in a remote session's mouth is its own boundary.
        let mut placement = match (spec.placement.clone(), spec.placement_asked) {
            // A child of a session whose tools are in a guest on that host gets a guest of its
            // own there, for the reason a VM's children get their own VM.
            (Placement::Host, false) if self.base.placement.host().is_some() => {
                let parent_host = self.base.placement.host().unwrap_or_default().to_string();
                match &self.base.placement {
                    Placement::RemoteVm(_) => Placement::RemoteVm(parent_host),
                    _ => Placement::Remote(parent_host),
                }
            }
            // A child nobody placed is a seat with no head, so `[seat] default` places it: a VM
            // unless the file says otherwise, and this box with one line when it cannot - UNLESS its
            // parent runs at `allow-all` on this box, whose child sits where its parent sits
            // ([`Self::seat_of_an_unplaced_child`]). A tool's own HELPER is not that kind of
            // child - it is one read whose answer is used in place, and a boot per part of a
            // digest would cost more than the work.
            (Placement::Host, false) if !spec.helper && self.base.seat_default_applies => {
                let (default, unreadable) = crate::seat_default::default_for(
                    &self.base.workspace,
                    self.base.read_project_config,
                );
                let decided = crate::seat_default::decide(
                    None,
                    self.seat_of_an_unplaced_child(),
                    default,
                    &crate::seat_default::Doctor,
                );
                if let Some((code, said)) = decided.warning {
                    self.say_here(&code, said);
                }
                if let Some(why) = unreadable {
                    self.say_here(crate::seat_default::FELL_BACK, why);
                }
                decided.placement
            }
            (asked, _) => asked,
        };
        // A VM holds one repository, and a session above several has no one tree to copy: the model names it
        // with `repo`, and the copy is that repository or nothing. When the DEFAULT asked for the VM and no
        // tree can be named, the child runs here instead with a line: a seat nobody switched on must not be a
        // spawn that refuses.
        let copy = vm_copy_for(
            placement == Placement::Firecode,
            spec.worktree.is_some(),
            spec.vm_source.as_deref(),
            &self.base.workspace,
        );
        let vm_copy = match copy {
            Ok(copy) => copy,
            Err(why) if placement == Placement::Firecode && !spec.placement_asked => {
                self.say_here(
                    crate::seat_default::FELL_BACK,
                    format!(
                        "[seat] default = \"vm\" places this subagent in a firecode VM, and the \
                         tree to copy cannot be named: {why}. Its tools run on this box instead"
                    ),
                );
                placement = Placement::Host;
                None
            }
            Err(why) => return Err(why),
        };
        Ok((placement, vm_copy))
    }

    /// A VM child's life is its turn's: close the backend, keep what died with it, say
    /// where the work went, and hand its branch to the queue. There is no later to answer in.
    fn finish_a_vm_child(
        &self,
        sub: &mut Harness,
        reply: Reply,
        answer: &AnswerOnce<'_>,
        sub_id: &str,
    ) -> String {
        // Read before the close: the close is what kills them.
        let lost = sub.jobs_lost_with_the_vm();
        let landed = sub.close_backend();
        let mut said = match landed {
            Some(where_) => format!("{}\n\n[subagent placement] {where_}", reply.text),
            None => reply.text,
        };
        // A job killed with the VM is not a job that finished, and neither is the turn that
        // left it running in a substrate it then closed. The status carries the lost line
        // itself, so the answer it is given must not.
        let status = vm_child_finish(&lost, said.clone());
        if let Some(line) = vm_jobs_lost_line(&lost) {
            said.push_str("\n\n");
            said.push_str(&line);
        }
        answer.say(status);
        // The child has finished, so its branch goes to the queue: this is the finish, and the two notices
        // (this one and a later `task_result`) are one entry under one id.
        self.enqueue_finished(sub_id);
        said
    }

    /// The child's own config, settled from its spawn spec: worktree and build cache, VM tree and
    /// attachment, local model address and sampling. Facts about the call, not the parent, so they
    /// cannot ride `..base.clone()`. The project's parameters for the child's seat are the caller's,
    /// because they are read at the spawn.
    #[allow(clippy::too_many_arguments)]
    fn seat_the_child(
        base: &Config,
        cfg: &mut Config,
        spec: &letibot_tools::builtins::task::TaskSpec,
        vm_copy: &Option<std::path::PathBuf>,
        placement: &Placement,
        sub_endpoint: &Option<Endpoint>,
        sub_local: &Option<letibot_provider::keys::LocalModel>,
        sub_switch: &Option<LocalSwitch>,
        sub_window: Option<Option<u64>>,
    ) {
        // The worktree `task_start` arranged is the child's workspace, not the parent's tree: a child whose
        // workspace is not the worktree the tool reported would work in the wrong tree while the answer said
        // otherwise. `None` is a plain `task`, which keeps the parent's workspace.
        if let Some(wt) = &spec.worktree {
            cfg.workspace = std::path::PathBuf::from(&wt.path);
            // And the main tree's build cache, through the child's environment and never a file in its tree.
            // Computed from the worktree itself, so a child brought back after a restart gets the same pair.
            cfg.build_env.retain(|(k, _)| k != "CARGO_TARGET_DIR");
            cfg.build_env.extend(worktree_build_env(wt));
        }
        // And the tree a VM placement copies, when the caller named one that is not the child's workspace: the
        // spawn is the one place that turns a spec into a session, and a child whose VM copied another tree is a
        // record that does not match what happened. `None` leaves the field as the parent had it.
        if let Some(src) = &vm_copy {
            cfg.vm_source = Some(src.clone());
        }
        // A child of a session in a VM lives in that VM unless it asks for one of its own, the same VM down a
        // whole chain: `host` is the tool's *your own boundary*, which for a VM session is the VM. Named the way
        // the parent's backend named it, its worktree when that was mounted and its copy under the cache otherwise.
        let parent_vm = base.vm_attach.clone().or_else(|| {
            (base.placement == Placement::Firecode).then(|| {
                if base.vm_mounts_workspace() {
                    base.workspace.clone()
                } else {
                    letibot_tools::firecode::project_for(&base.vm_copy_source(), &base.session_id)
                }
            })
        });
        cfg.vm_attach = match placement {
            Placement::Host => parent_vm,
            Placement::Firecode => None,
            // A remote child is not inside the parent's VM, and its own checkout is
            // arranged by its `open` (`SshBackend::place`) rather than attached.
            Placement::Remote(_) | Placement::RemoteVm(_) => None,
        };
        // A child given a VM of its own copies (or mounts its worktree), as before - only the
        // session `--vm` placed works in the folder itself, and its attached children with it.
        cfg.vm_mount = false;
        // The parent's acceptance check rides to the child's VM the same way: on the spec, into
        // the child's config at the spawn, and from there onto `firecode up` (`Harness::open`).
        cfg.vm_verify = spec.vm_verify.clone();
        // And the local model's own address, alias and sampling, after the spread, because `..base.clone()`
        // would otherwise put the parent's back - and the other weights' vocabulary, dialect and marker when
        // the probe said so: the child's engine, prefix and row are built from these, its spawns compare them.
        if let (Some(e), Some(m), Some(switch)) = (&sub_endpoint, &sub_local, &sub_switch) {
            seat_local_model(cfg, e, m, switch);
        }
        if let Some(w) = sub_window {
            cfg.context_window = w;
            // The child's ledger is its own conversation, so it has no measured ratio:
            // the provider's number stands rather than the parent's scaled one.
            cfg.ledger_scale = None;
        }
    }

    /// The spawn's own thread, from the placement to the child's ending. `pub(crate)` so a test in
    /// `harness::tests` can drive the one path a stop has to reach: this is where a kill that landed
    /// while the child was opening is read (R519).
    pub(crate) fn run_to_completion(
        &self,
        sub_id: &str,
        prompt: &str,
        spec: &letibot_tools::builtins::task::TaskSpec,
        slot: &Arc<TaskSlot>,
        progress: &mut dyn FnMut(&str),
        restart: Option<&str>,
    ) -> Result<String, String> {
        use letibot_tools::builtins::task::Placement;
        // Stopped before anything was placed: no VM is booted and no tree is copied for it.
        if slot.was_killed() {
            return Err(STOPPED_BEFORE_ITS_TURN.into());
        }
        let role = spec.role.as_str();
        // The downgrade is a union of what this session was denied, what this call asks and what the
        // role's `access:` refuses, so a downgraded session cannot spawn a wider child by naming a role.
        let profile = crate::profiles::resolve(
            &crate::profiles::table(&self.base),
            if role.is_empty() { "coder" } else { role },
        )?;
        let downgrade = match &profile.access {
            Some(access) => self.base.downgrade.and(&spec.downgrade).and(access),
            None => self.base.downgrade.and(&spec.downgrade),
        };
        // A Claude Code child runs its tools on this box, so no default VM is chosen for it.
        let claude = self.claude_child(spec, &profile).transpose()?;
        let (placement, vm_copy) = match claude {
            Some(_) => (Placement::Host, None),
            None => self.child_placement(spec)?,
        };
        // A subagent is a real session: its id was minted by `start` and is unique because `mint_sub_id` made
        // it so, with a nanosecond so a restart cannot collide with a persisted child and an ordinal so two
        // children of one nanosecond do not share a handle. The title is the subtask's first line.
        let spawned = std::time::Instant::now();
        let sub_id = sub_id.to_string();
        let title = subagent_title(prompt);
        // The subagent seats the seat its profile names, coder when none was named. An unknown name is
        // refused rather than seated as coder, which would give it more than it was meant to have.
        let seat = Seat::parse(profile.seat())?;
        let parent = self.base.session_id.clone();

        // Publish the state on the parent's hub so a head attached there sees the spawn and finish. The
        // model is the call's, then what the operator chose for this session's subagents, then the role's
        // and the tree's; an absent `model:` must not keep the parent's window while the daemon's own
        // server answered. One door for that word, so `start`'s check and this resolution cannot
        // disagree about where the child lands.
        let named = self.the_word_this_spawn_names(spec, &profile);
        // And measure the local window when nobody remembered one: `retune_window` fills it only on the way
        // out to a first provider, so a session that STARTED on one never measured its own server. `served_ctx`
        // is the same `/props` read the daemon's start makes.
        let local_window = {
            let remembered = *self.local_window.lock().unwrap_or_else(|e| e.into_inner());
            match remembered {
                Some(w) => Some(w),
                None => Some(letibot_turn::serving::served_ctx(&self.base.endpoint)),
            }
        };
        // No model named is the parent's model - the one it is RUNNING on, not the one it opened
        // on - and a NAMED one goes through the same door `/models` uses. Both produce the four
        // facts a spawn needs and neither is allowed to guess. Both read the SESSION's providers
        // file: a door is a name plus that file, and `hosting`, `window` and `tail_share` are
        // answered by the pair.
        let providers_file = self.base.providers_file.as_deref();
        let parents = self.the_parents_model();
        let chosen = match (&claude, &named) {
            // Claude Code reports its own window on the first turn.
            (Some(c), _) => Ok(SubagentModel {
                label: c.name(),
                provider: None,
                window: None,
                local: None,
            }),
            (None, Some(want)) => subagent_model_in(providers_file, want, local_window),
            (None, None) => inherited_spawn_model_in(providers_file, &parents, local_window),
        };
        let (sub_model, sub_provider, sub_window, sub_local) = match chosen {
            Ok(m) => (m.label, m.provider, Some(m.window), m.local),
            Err(why) => return Err(why.join("; ")),
        };
        // The name the refusals below use: what was asked for, or what was inherited.
        let want: &str = named.as_deref().unwrap_or(&sub_model);
        // A declared local model: one `/props` probe decides the weights, and other weights mean the child gets
        // THEIR vocabulary and dialect, or it would render one template onto another's weights. The window is
        // this box's, so a block stating none is probed rather than inherited.
        let mut sub_foreign: Option<ForeignWeights> = None;
        let (sub_endpoint, sub_window, sub_switch) = match &sub_local {
            Some(m) => {
                let want_at =
                    parse_local_url(&m.url).map_err(|e| format!("[model.\"{}\"] {e}", m.name))?;
                // The switch's own decision, on the parent's vocabulary, which is optional as everywhere else: a
                // byte-vocabulary parent cannot give a child SAME weights, so the child gets the target's own.
                // Its dialect is the family basis for the same reason: with no vocabulary the parent has
                // nothing to say about what family the target's edited template belongs to.
                let family = self.base.vocab_gguf.is_some().then_some(self.base.dialect);
                let switch =
                    local_switch_decision(&want_at, m, self.base.vocab_gguf.as_deref(), family)?;
                if let LocalSwitch::OtherWeights { dialect, gguf, .. } = &switch {
                    sub_foreign = Some(self.foreign_weights(gguf, *dialect, &want_at)?);
                }
                let w = match sub_window {
                    Some(Some(w)) => Some(Some(w)),
                    _ => Some(letibot_turn::serving::served_ctx(&want_at)),
                };
                (Some(want_at), w, Some(switch))
            }
            None => (None, sub_window, None),
        };
        // And a window nobody can name may still be the parent's own, if the child runs on the parent's own
        // MODEL: same model, same window, which is the case the catalogue cannot answer. A child on a different
        // model never inherits it, which is the defect being fixed.
        let sub_window = match sub_window {
            Some(Some(w)) => Some(Some(w)),
            _ if runs_on_the_parents_model(&sub_provider, &parents) => {
                Some(self.base.context_window)
            }
            _ => sub_window,
        };
        if claude.is_none()
            && let Some(why) = child_window_refusal(
                want,
                sub_window,
                nearest_named(
                    want,
                    self.base.providers_file.as_deref(),
                    &letibot_provider::catalogue::Catalogue::load(),
                )
                .as_deref(),
            )
        {
            return Err(why);
        }
        let task = prompt.to_string();
        // The child's name, on every state of its row (`TaskSlot::slug`).
        let sub_slug = slot.slug.clone().unwrap_or_default();
        let publish = |state: &str, said: &str, answer: Option<String>| {
            // The ending is claimed here first, so the thread's exit knows not to say a second one.
            if matches!(state, "done" | "failed") {
                slot.claim_ending();
                // And a `stopping` row this said is no longer open: the terminal word is on the hub.
                slot.an_ending_has_been_said();
            }
            if let Some(hub) = self.registry.get(&parent) {
                hub.publish(SessionEvent::Subagent {
                    subagent_id: sub_id.clone(),
                    state: state.to_string(),
                    prompt: said.to_string(),
                    role: seat.as_str().to_string(),
                    task: task.clone(),
                    model: sub_model.clone(),
                    answer,
                    slug: sub_slug.clone(),
                });
            }
        };

        // `opening`, not `running`, until the child is actually open: a spawn that said running from this line
        // was listed in the pane while its VM was still copying, and pressing Enter led to an empty conversation.
        // `running` is published below, once the harness is open and the hub is in the registry.
        self.tasks.record(crate::tasks::TaskEntry {
            name: sub_id.clone(),
            role: seat.as_str().to_string(),
            state: "opening".into(),
            tokens: 0,
            elapsed: 0.0,
            prompt: title.clone(),
            parent: parent.clone(),
        });
        publish("opening", &title, None);
        // Every early return from here on records the failure rather than leaving a `running` row, and settles
        // the slot as it does, since this function no longer returns to a caller that settles for it. And a
        // worktree child's every ending carries what its branch does not hold, the answer and every `fail` alike.
        let the_deliverable = spec
            .worktree
            .as_ref()
            .and_then(deliverable::Deliverable::of);
        // On the slot as well as the guard: the guard settles the turn, and the slot is what the
        // thread's own exit has when it comes to reaping a failed child's tree.
        slot.set_deliverable(the_deliverable.clone());
        let answer = AnswerOnce::new(slot).with_deliverable(the_deliverable.clone());
        let fail = |why: String| {
            answer.say(letibot_tools::builtins::task::TaskStatus::Failed { why: why.clone() });
            self.tasks.record(crate::tasks::TaskEntry {
                name: sub_id.clone(),
                role: seat.as_str().to_string(),
                state: "failed".into(),
                tokens: 0,
                elapsed: spawned.elapsed().as_secs_f64(),
                prompt: why.clone(),
                parent: parent.clone(),
            });
            publish("failed", &why, None);
            why
        };
        // What this child's commands may see: this session's perimeter at the tight level, narrowed
        // by the table the spawn named and widened by what the operator granted it and by nothing
        // else. Composed HERE, before the seat, so its own children start from what it got.
        let child_perimeter = {
            let parent_perimeter = match self.base.perimeter.clone() {
                Some(p) => (*p).clone(),
                // A fixture that never opened a seat has no perimeter of its own, and its level's
                // default is what it would have got. A bad table was already refused at open.
                None => crate::perimeter::of(&self.base).unwrap_or_else(|_| {
                    letibot_tools::exec::perimeter::Perimeter::default_for(
                        letibot_tools::exec::seat::Level::of(
                            self.base.parent_session_id.as_deref(),
                        ),
                    )
                }),
            };
            match crate::perimeter::child_of(
                &parent_perimeter,
                spec.perimeter.as_deref(),
                &self.base.leticode.perimeters,
                &spec.widen,
                spec.widen_because.as_deref(),
            ) {
                Ok(p) => p,
                Err(why) => return Err(fail(why)),
            }
        };

        #[allow(unused_mut)]
        let mut wiring = letibot_sessionlog::registry::SessionWiring {
            // The child's own model when it has one, so its session row and the
            // picker name what actually answers it; the parent's otherwise.
            model: if sub_model.is_empty() {
                self.base.model.clone()
            } else {
                sub_model.clone()
            },
            dialect: sub_foreign
                .as_ref()
                .map(|f| f.dialect.name())
                .unwrap_or_else(|| self.base.dialect.name())
                .to_string(),
            // The box that will answer this child, which is not the daemon's own when it was seated on a
            // declared local model. The row is what the picker and the store show, and a row naming the wrong
            // address is the same silent-provenance defect as a model name that does not match.
            endpoint: sub_endpoint
                .as_ref()
                .map(|e| e.authority())
                .unwrap_or_else(|| self.base.endpoint.authority()),
            workspace: self.base.workspace.display().to_string(),
        };
        // Built, not registered: nothing can switch into it, and the worker is not
        // told to open it, until `open_with_registry` below has succeeded.
        let sub_hub = self.registry.new_hub(sub_id.clone());
        // This thread is the session's one reader - marked before the hub can be
        // adopted, so there is no instant in which the daemon's worker can see the child and take
        // a command off its queue. See `letibot_sessionlog::hub::Owner`.
        sub_hub.owned_by_its_own_thread();

        // This session's `brief_worktree` layer says what a worktree child is told and may drop
        // a class of its tools. Asked before the config is built, because a seat narrowed after the
        // seat is seated is a child that has already answered with what it should not have.
        let shaped = self.child_brief(&sub_hub, spec, the_deliverable.as_ref());
        let downgrade = match &shaped {
            Some(shape) => downgrade.and(&shape.downgrade),
            None => downgrade,
        };
        if claude.is_some() && !downgrade.deny.is_empty() {
            return Err(fail(
                "not on Claude Code: this child's brief narrows its access, and Claude Code runs \
                 every tool it has"
                    .into(),
            ));
        }

        let point = self.point();
        // A reviewer's point is the session that put its branch up, when that one is open here at
        // `allow-all`: then THAT is the point handed down and the session it is held under, and the
        // settings row says whose it is. Every other child has its parent's, as before.
        let inherited = self.inherited_point_of(spec.point_of.as_deref());
        let mut sub_cfg = Config {
            session_id: sub_id.clone(),
            title: title.clone(),
            seat,
            // The caller's word - the only source that exists before the child does (it is
            // minted, configured and opened before anything registers it). The rule itself is
            // `Registry::parent_for`, applied at the child's open.
            parent_session_id: Some(parent.clone()),
            point_of: inherited.as_ref().map(|(owner, _)| owner.clone()),
            // The parent's point, read LIVE and not off `base`, which is the config as it stood at the parent's
            // open: a child built from that came up at the point its parent had OPENED at. Whether this child's
            // seat can carry the point is `Mode::inherited_by`'s, which clamps and says so.
            mode: inherited.map(|(_, point)| point).unwrap_or(point),
            // One level down, incremented once and only here: it rides the config the child is built from,
            // the way `unconfined` does, so a grandchild's depth is 2 with no chain walk, and `start` refuses the
            // spawn at the cap before this is reached.
            depth: self.base.depth + 1,
            downgrade,
            placement: placement.clone(),
            // The child's own perimeter, composed above. Its children inherit this one and at most
            // this one: a widening the operator answered for is not handed to a grandchild by
            // accident, and never past what it was granted.
            perimeter: Some(std::sync::Arc::new(child_perimeter)),
            // The child's own model, when it has one. `provider` is the whole switch:
            // `None` is the daemon's own server, exactly as `/models local` means, and a
            // `ProviderConfig` is a cloud preset whose key `models_choice` already checked.
            provider: sub_provider,
            // And this spawn's own stop, asked by every placement step below: `job_kill` on a child
            // that has not opened yet has no hub to interrupt, so the flag is the whole of what it
            // can set, and the opening has to look for it (R519).
            stop: {
                let slot = slot.clone();
                letibot_tools::builtins::task::Stop::asked(move || slot.was_killed())
            },
            ..self.base.clone()
        };
        // The skills this child was started with, when the call named any - the child's own
        // list REPLACES the one it inherited through `..self.base.clone()`, so a parent that was
        // started with three does not hand all three to a child asked for one.
        if !spec.skills.is_empty() {
            sub_cfg.skills = spec.skills.clone();
        }
        // The child's prompt is composed for its own seat, not inherited: the parent's names doors a
        // child lacks. A parent on a given prompt hands that down. The role adds its overlay over the
        // parent's tool table, so a profile only narrows; a config with no overlay composes no prompt.
        if sub_cfg.seat_overlay.is_some() {
            sub_cfg.seat_overlay = crate::profiles::overlay(
                Some(profile),
                Some(crate::harness::open::role_for(&self.base).tools),
            );
        }
        sub_cfg.seat_facts = None;
        Self::seat_the_child(
            &self.base,
            &mut sub_cfg,
            spec,
            &vm_copy,
            &placement,
            &sub_endpoint,
            &sub_local,
            &sub_switch,
            sub_window,
        );
        // And the project's parameters for the seat this child was seated on, which are the last
        // word on how it samples: the file beats the `[model.*]` profile, the way the project beats
        // `~/.config/letibot/` everywhere else. Read at the spawn, as the model word was, so a file
        // an operator edits under a running daemon is the one the next child samples on. They touch
        // `sampling` and not the window, which belongs to the box answering.
        apply_spawn_parameters(&mut sub_cfg, &self.spawn_leticode_now(), seat.as_str());
        if let Some(choice) = &claude {
            sub_cfg.engine = crate::claude_engine::Engine::Claude;
            sub_cfg.claude = choice.clone();
        }
        // A review has a deadline, so a reviewer cannot wait out a usage limit: the gatekeeper
        // seat a reviewer is spawned as follows the fallback, never waiting while it is free.
        if role == "gatekeeper" {
            sub_cfg.on_limit = crate::leticode_config::OnLimit::Switch;
            sub_cfg.wait_if_within = std::time::Duration::ZERO;
        }

        // And say which wall the child plans against, and WHICH TREE its VM is booted on, in the line a person
        // is already reading: nothing else records either, and the sentence must not say *copying the workspace*,
        // which is wrong for a session seated above its repository. The tree is `vm_copy_source`'s read.
        let on_window = match sub_window {
            Some(Some(w)) => format!(" on {sub_model} ({w} token window)"),
            _ => format!(" on {sub_model}"),
        };
        progress(&match placement {
            Placement::Host if sub_cfg.vm_attach.is_some() => format!(
                "opening subagent {} inside this session's own VM — the same tree, toolchain and \
                 memory{on_window}",
                letibot_sessionlog::registry::short_id(&sub_id)
            ),
            Placement::Firecode => format!(
                "opening subagent {} in a firecode VM: copying {}, booting{on_window}",
                letibot_sessionlog::registry::short_id(&sub_id),
                sub_cfg.vm_copy_source().display()
            ),
            Placement::Remote(ref host) => format!(
                "opening subagent {} on {host}: sending {} over as a checkout, on branch \
                 remote/<its short id>{on_window}",
                letibot_sessionlog::registry::short_id(&sub_id),
                sub_cfg.vm_copy_source().display()
            ),
            Placement::RemoteVm(ref host) => format!(
                "opening subagent {} in a firecode VM on {host}: sending {} over as a checkout \
                 and booting the guest there{on_window}",
                letibot_sessionlog::registry::short_id(&sub_id),
                sub_cfg.vm_copy_source().display()
            ),
            _ => format!(
                "opening subagent {}{on_window}",
                letibot_sessionlog::registry::short_id(&sub_id)
            ),
        });

        // Reassemble the shared parts so the sub harness can borrow them: cheap, since the vocabs and the wiring
        // are already `Arc`. Except when the child was seated on other weights, where those two are the TARGET's
        // and every other part stays the daemon's, because a child on another model is still this tree's child.
        let parts = Parts {
            vocab: sub_foreign
                .as_ref()
                .map(|f| f.vocab.clone())
                .unwrap_or_else(|| self.vocab.clone()),
            wiring: sub_foreign
                .as_ref()
                .map(|f| f.wiring.clone())
                .unwrap_or_else(|| self.wiring.clone()),
            mode_store: self.mode_store.clone(),
            tasks: self.tasks.clone(),
            lsp: self.lsp.clone(),
            skills: self.skills.clone(),
            // And the daemon's board map is the one thing a child must SHARE exactly: its own board lands here at
            // its open and its parent's `todo_write` finds it through the same map. A fresh map per child would
            // make a grandchild unaddressable by everybody above it.
            child_boards: self.child_boards.clone(),
            reviews: self.reviews.clone(),
            claude: self.claude.clone(),
            // The child joins this tree's watcher set: the parent's own, which carries the tree's ROOT for a
            // permission card and the level above for what this session cannot drain. At depth 1 the parent's set
            // already carries the same root, so the card reaches the head with no chain walk.
            tree_watch: self.tree_watch.lock().expect("tree watch").clone(),
            // And the child shares this tree's handle list, the other half of *every ancestor's handle can be
            // collected from any level*: a grandchild pushed into this list is collectable and killable by the root.
            tree_slots: Some(self.slots.clone()),
            // And the tree's head answers (the ask route): a child has no head, so an `ask` is posted to the
            // tree's ROOT and the root's `Answers` settles it. Handed down through `Parts` like the watcher set, and
            // `None` is a tree with no head-wired adjudicator, which the child's adjudicator refuses by name.
            tree_head: self
                .head_answers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            // The daemon's tree table is the daemon's: a child's own entry lands in it as it opens.
            trees: self.trees.clone(),
            // And so are the hubs: a card a child raises reaches a head attached to any session of
            // this daemon, not just its own tree's.
            hubs: self.hubs.clone(),
            // And the standing provider troubles: a door that answers for the parent lifts the
            // child's notice too, and the other way round.
            provider_troubles: self.provider_troubles.clone(),
            // And the tree's shadow: a child has none of its own (`shadow::watches` refuses a
            // session with a parent), so its cards are offered to the ROOT's. `None` on every box
            // with `[shadow]` off, and for a tree whose root is not an oracle.
            tree_shadow: self.tree_shadow.clone(),
        };

        // The child's adjudicator: its asks surface at the tree's ROOT. A child does not deny every `ask` on a
        // policy: the card goes to the session whose head exists. The addressing is `subagent_ask_target`'s,
        // which says why the root comes from the watcher set rather than from the parent chain.
        let (sub_tree_root, sub_head) = subagent_ask_target(
            &self.registry,
            parts.tree_watch.as_deref(),
            &parent,
            parts.tree_head.as_ref(),
        );
        let sub_adjudicator = crate::answers::SubagentAdjudicator::new(
            letibot_sessionlog::event::SubagentAsk {
                handle: sub_id.clone(),
                // The task's first line - the same title the picker row and the parent's
                // `Subagent` event carry, so the card names the child the way every other
                // surface does.
                task: title.clone(),
                root: sub_tree_root.clone(),
                ..Default::default()
            },
            sub_head,
        )
        .with_gate(crate::shadow::permission::asker_gate(
            &sub_cfg.permission,
            &sub_cfg.workspace,
        ));

        let mut sub = Harness::open_with_registry(
            &parts,
            sub_cfg,
            sub_hub.clone(),
            Some(Box::new(sub_adjudicator)),
            None,
            self.registry.clone(),
        )
        .map_err(|e| fail(e.to_string()))?;
        // The parent reads this child's jobs through the child's own table, so the slot holds it from
        // the moment the harness exists — before the child's first turn can start anything. `None` for
        // a backend that starts no processes, which the listing reads as "nothing to say about this
        // child" rather than as "this child holds nothing".
        slot.set_processes(sub.runtime.backend.processes_arc());
        // Held under this session's live point, so a `/mode` on the child cannot widen past it and
        // a later narrowing here narrows the child too. A child held under ANOTHER session's point
        // reads that one from the tree table through its own ceiling: this cell is not its parent's.
        if sub.config().point_of.is_some() {
            sub.follow_its_parent();
        } else {
            sub.follow_parent(self.point.clone());
        }
        // The child's own row holds what it was working under: a child reopened after a restart comes
        // back on the model it was moved to, and one whose park is still running comes back parked
        // rather than spending the same refusal again. A fresh child has no row, so both are no-ops.
        sub.restore_provider_choice();
        sub.restore_limit_state();
        // And the door it is on is written down, which is the row the restore above reads: a child
        // spawned with no `model:` has no switch to record, so without this its own door lived only
        // in `model_id` and a session the daemon's worker reopened for it kept the DAEMON's model
        // instead (mac1 #4508).
        sub.keep_the_door_it_runs_on();
        // Open. Now it is a session a head can switch into, and now it is running. Adopted into the REGISTRY and
        // not into `Sessions::open`, which is the constraint: a head can peek and attach while the daemon holds
        // no harness for it, and the daemon serves it by handing the wake to the thread that owns it.
        self.registry
            // Cloned, because the serving loop below needs it back: this hub is the child's
            // queue, and `serve_child` blocks on it until the daemon closes it - so the same
            // `Arc` the registry was given is the one the child serves from.
            .adopt(sub_hub.clone(), title.clone(), wiring, Some(parent.clone()))
            // A taken id here is a MINTING bug, and it says so: `mint_sub_id` is supposed to make this
            // unreachable, and the quiet symptom is a child's whole reply that cannot be collected, since
            // `task_result` finds the first slot under a handle. Reported as what it is, not as the child failing.
            .map_err(|e| {
                fail(format!(
                    "the id `{sub_id}` was already taken ({e}). That is a MINTING bug, not \
                     this child failing: the id is the handle `task_result` collects by, so a \
                     duplicate makes a reply unreachable. The mint has to be made unique — see \
                     `mint_sub_id` — rather than the reply written off."
                ))
            })?;
        // The role it is seated as, for the picker's row: the PROFILE's name (`explore`, `coder`),
        // which is the word the parent asked for and the row's own reader can act on.
        self.registry
            .set_role(&sub_id, &crate::profiles::role_name(sub.config()));
        // From here every exit of this thread closes the session and takes it out of the registry, through this
        // one guard: before it, three exits left the hub registered with nobody reading it. Declared
        // AFTER `sub`, so it drops first, before the harness and whatever holds its `HostProcesses`.
        let _session = ChildSessionGuard {
            registry: &self.registry,
            trees: &self.trees,
            id: &sub_id,
        };
        // A kill that reached the slot while the child was opening: no first turn is run, and the
        // substrate goes WITHOUT its work - a child that never ran a turn made none, and a copy-back
        // for it spends minutes delivering nothing (R519).
        if slot.was_killed() {
            sub.discard_backend();
            self.retire_an_empty_tree(&sub_id);
            return Err(fail(STOPPED_BEFORE_ITS_TURN.into()));
        }
        // The child's own stack, installed before its first turn can call a tool: without a host
        // every hook in a child is a no-op, and a reviewer's `review_verdict` cannot be guarded.
        open_the_childs_plugins(self, &sub, &sub_id);
        self.tasks.record(crate::tasks::TaskEntry {
            name: sub_id.clone(),
            role: seat.as_str().to_string(),
            state: "running".into(),
            tokens: 0,
            elapsed: spawned.elapsed().as_secs_f64(),
            prompt: title.clone(),
            parent: parent.clone(),
        });
        publish("running", &title, None);
        progress(&format!(
            "subagent {} open after {:.1}s — running; ctrl-g lists it, enter attaches",
            letibot_sessionlog::registry::short_id(&sub_id),
            spawned.elapsed().as_secs_f64()
        ));
        // And if it is NOT at this session's point, say so where the person is looking: the child's own settings
        // row carries the same sentence for whoever opens its pane, and this is the half the parent's reader gets.
        if sub.config().mode.name != point.name {
            progress(&format!(
                "subagent {} opened at `{}`, not this session's `{}` — {}",
                letibot_sessionlog::registry::short_id(&sub_id),
                sub.config().mode.name,
                point.name,
                sub.mode_source()
            ));
        }

        // Through the seam every session has, which is the child's whole defect: a bare `submit` returned
        // `ContextWall` and nothing reacted, so the task failed with a notice promising a compaction nothing
        // attempted. The task is the child's first turn through the shared tail, with the owner later turns use.
        let mut turns = ChildTurns::new(&sub, &sub_id, crate::sessions::TodoNagClock::new())
            .with_record(slot.record.clone())
            .with_slot(slot);
        // The branch is the deliverable, said in the brief and checked as each turn ends: one nudge if the tree
        // is dirty. Set for a RESUMED child too, since its placement comes back with it and an interrupted child
        // is the likeliest of all to hold uncommitted work.
        sub.set_deliverable(the_deliverable.clone());
        // The task is the parent's words and the worktree facts the harness's, each its own row: the
        // parent model's text is not the operator's, so it can never be cited as their consent.
        let worktree = brief_rows(
            the_deliverable.as_slice(),
            shaped.as_ref().and_then(|s| s.brief_add.as_deref()),
            sub.config(),
        );
        // A RESUMED child carries on; a fresh one is asked. `restart` is the notice a child brought back reads:
        // its session was reopened from the store under the same id, so the conversation it continues is its own.
        // A child whose daemon died before its first row has nothing to continue and is asked its task.
        if restart.is_some() {
            // And a child of a child comes back with its parent - this session's own records
            // are read the way a root's are when the daemon opens it.
            sub.restore_after_restart();
            sub.resolve_ended_waits();
        }
        let restart = restart.filter(|_| {
            sub.resumed().is_some()
                && sub
                    .items()
                    .iter()
                    .any(|i| matches!(i, TranscriptItem::User { .. }))
        });
        // What was said to this child while nothing could hear it (a child still starting, or one
        // the daemon's death kept from a child mid-turn): delivered after the words that open this
        // turn, each marked in the commit that stores its row.
        sub.deliver_what_was_kept();
        let first =
            crate::turn_tail::run_turn(&mut sub, &mut turns, crate::turn_tail::Door::Prompt, |h| {
                match restart {
                    Some(notice) => h.continue_after_restart(notice).map(Some),
                    None => h
                        .parents_message_turn(&parent, prompt, worktree, None)
                        .map(Some),
                }
            })
            .expect("a prompt always runs a turn");
        // A park on a provider limit is not a failure: the same turn resumes on the fallback model
        // or after the reset, and what the child says then is its answer.
        let first = match first {
            Err(HarnessError::LimitParked { said }) => {
                publish(
                    "running",
                    &format!("{title} - {LIMIT_PARK_CLAUSE}: {said}"),
                    None,
                );
                let exit = serve_child_with(
                    &mut sub,
                    &sub_hub,
                    &sub_id,
                    &mut turns,
                    Some(ChildHold::Limit),
                );
                match (exit, newest_answer(&sub)) {
                    (ChildExit::Settled, Some(text)) => Ok(Reply {
                        text,
                        metrics: Vec::new(),
                        rounds: 0,
                        tool_calls: 0,
                        truncated: false,
                    }),
                    _ => Err(HarnessError::LimitParked { said }),
                }
            }
            other => other,
        };
        let reply = match first {
            Ok(reply) => reply,
            Err(e) => {
                // Its own children end with it: a child whose first turn FAILED while its children worked left them
                // running with nobody to report to, and a VM child keeps its VM up while it runs, so orphaned
                // grandchildren held VM slots for a day. Stopped before the backend is closed, as a stop does.
                a_child_that_ends_stops_its_own(Some(&sub.subagents), &sub.hub);
                // What this child held ends here, in the failure itself, since there is no answer to carry it.
                // The tree goes first: a survivor handed to the parent keeps its directory, which the following reap removes.
                let mut why = said_failure(&e);
                let heir = self.heir();
                // The daemon's own stop is what ended this turn, not the child: its row stays
                // `running` and the next daemon resumes it into this tree, so the tree is not
                // debris. `retire_an_empty_tree` keeps the same rule (`finish_child_thread` is
                // where it was first written).
                let stopped = self.registry.is_stopping();
                let said = a_failed_childs_ending(
                    || {
                        if stopped {
                            Ok(())
                        } else {
                            deliverable::reap_failed(the_deliverable.as_ref())
                        }
                    },
                    || {
                        // Only a host child's leftovers can outlive it; a VM's die with the VM.
                        // And a restart KEEPS them rather than settling them: see `end_the_estate`.
                        (placement == Placement::Host)
                            .then(|| {
                                sub.end_the_estate(heir.as_deref(), self.registry.is_restarting())
                            })
                            .flatten()
                    },
                );
                // And the slot stops holding a tree that is already gone, so the thread's own
                // exit does not look for it a second time.
                slot.set_deliverable(None);
                if let Some(said) = said {
                    why.push_str(&format!("\n\n[estate] {said}"));
                }
                // The backend is closed on this exit too, so a child whose first turn failed leaves no watchers
                // or cgroups behind. Jobs it had in a VM die with that VM, said here because this exit has no
                // answer to carry the line.
                if placement != Placement::Host
                    && let Some(line) = vm_jobs_lost_line(&sub.jobs_lost_with_the_vm())
                {
                    why.push_str("\n\n");
                    why.push_str(&line);
                }
                sub.close_backend();
                // And its tree, when the branch carries nothing and the tree is clean: a failed
                // child leaves a worktree nobody lands and nothing else looked at.
                self.retire_an_empty_tree(&sub_id);
                return Err(fail(why));
            }
        };
        // A child with children still on their task is not done: its answer is held, each child's result reaches
        // it as a turn of its own, it is served meanwhile, and it is done when none is left unsettled, with the
        // newest answer. A VM child's VM stays up for the hold, which is what a child inside it needs.
        let mut reply = reply;
        if sub.unsettled_children() > 0 {
            publish(
                "running",
                &format!(
                    "{title} — answered, and holding its answer until its own subagents have \
                     answered"
                ),
                None,
            );
            let _ = serve_child_with(
                &mut sub,
                &sub_hub,
                &sub_id,
                &mut turns,
                Some(ChildHold::Children),
            );
            if let Some(newest) = newest_answer(&sub) {
                reply.text = newest;
            }
        }
        // A turn that ended over a job it started is not this child's answer, at ANY placement: it
        // is turned back once with the job named, at once, and answers again once it has waited on
        // it or killed it. A host child would otherwise report done while its work still runs.
        turned_back_for_its_jobs(
            &mut sub,
            &mut turns,
            &title,
            &mut reply,
            &|h: &Harness| h.open_jobs(),
            &|state, said| publish(state, said, None),
        );
        // A VM goes down with this turn, so the turn may not end over a job still running in it:
        // the VM is held, the child woken with each job's exit, and it goes when nothing is left -
        // before the "done" row, so the head never draws a finish it then retracts.
        if placement != Placement::Host
            && let Some(held) = held_said(&sub.open_jobs())
        {
            // Only ever with a job named: an empty `held` row is the row the operator could not
            // act on - `waiting`, and no job.
            publish("held", &held, None);
            let _ = serve_child_with(
                &mut sub,
                &sub_hub,
                &sub_id,
                &mut turns,
                Some(ChildHold::Jobs),
            );
            if let Some(newest) = newest_answer(&sub) {
                reply.text = newest;
            }
        }
        // What this child still holds open, read once and here: after its turn, after the holds
        // above, and at the one moment its answer would otherwise settle. A host child ONLY - a VM's
        // jobs were held for above (they die with the turn) and `finish_a_vm_child` is where that
        // ending is said.
        let open = match placement {
            Placement::Host => sub.open_processes(),
            _ => Vec::new(),
        };
        let waiting = waiting_on_jobs(&open);
        // Say what this turn ended over, where a HOST child's answer is decided: the child is
        // parked on these handles now, so each ending is the wake it waits for and not a batch
        // held for the cap. A VM's jobs died with its turn, so an empty set is honest there.
        if let Some(w) = sub.job_watchers() {
            w.ended_turn_over(&open);
        }
        // The bound is the plan check's, so a child that keeps ending over its jobs is not turned
        // back for ever: what is still running goes up IN the answer, where the parent acts on it -
        // unless this turn is not the child's answer at all. A WAITING child's words are kept for
        // the turn that ends the wait, and an answer that carried this line after the job had ended
        // would say the work was left running when it was not.
        if waiting.is_none()
            && let Some(said) = open_jobs_answer_line(&sub.open_jobs())
        {
            reply.text.push_str("\n\n");
            reply.text.push_str(&said);
        }
        let tokens: u64 = reply.metrics.iter().map(|m| m.predicted_tokens).sum();
        let first_line = reply.text.lines().next().unwrap_or("").to_string();
        // A host child's estate, settled before its answer: that answer is the last thing the parent
        // reads from it. A VM child's substrate dies with its turn, and `finish_a_vm_child` says so -
        // and a child that is WAITING is not over: settling its estate ENDS ITS SCOPES, which would
        // kill the very job it is blocked on. Its estate is settled by the call on the way out, when
        // the wait has ended and the child has gone quiet.
        let heir = self.heir();
        if waiting.is_none()
            && placement == Placement::Host
            && let Some(said) = sub.end_the_estate(heir.as_deref(), self.registry.is_restarting())
        {
            reply.text.push_str(&format!("\n\n[estate] {said}"));
        }
        // The journal's row for this child: `running` while it still holds a job, because a child
        // that has not finished must not have a row that says it has.
        self.tasks.record(crate::tasks::TaskEntry {
            name: sub_id.clone(),
            role: seat.as_str().to_string(),
            state: if waiting.is_some() { "running" } else { "done" }.into(),
            tokens,
            elapsed: spawned.elapsed().as_secs_f64(),
            prompt: first_line.clone(),
            parent: parent.clone(),
        });
        // The head's row: `held` for a child that is waiting on the work it started, which is the
        // word the tree already draws for exactly this, and `done` for one that has finished.
        match waiting_said(&open) {
            Some(said) => publish("held", &said, None),
            None => publish("done", &first_line, Some(first_line.clone())),
        }
        // A VM's life is its turn's, and closing it is where the placement sentence comes from, the one the parent
        // reads as where the work went. So a VM child answers the task and no more: its substrate cannot be held
        // open for a later question, and that is stated rather than discovered as silence.
        if placement != letibot_tools::builtins::task::Placement::Host {
            return Ok(self.finish_a_vm_child(&mut sub, reply, &answer, &sub_id));
        }
        // A host child's ending turn settles the parent's slot here, AS the turn ends rather than on
        // the way out of this function, because what follows does not end until the hub does -
        // settling from the return would let a park delay it for the life of the daemon.
        match &waiting {
            // The wait. A child that still holds a job has NOT answered: it is waiting on the work it
            // started, and the turn that job's ending wakes is where `Done` is said (`turn_end_news`).
            // Its branch is deliberately NOT enqueued - it may still commit - so the enqueue is the
            // one after `serve_child`, when the child has gone quiet. It stays reachable, which is the
            // park's whole reason: it cannot park while the job runs (`park_refusal`), so its thread
            // is here for the wake.
            Some(_) => answer.say_waiting(&open, &reply.text),
            // An answer, because the child holds nothing open.
            None => {
                answer.say(letibot_tools::builtins::task::TaskStatus::Done {
                    answer: reply.text.clone(),
                    // No reading here either, and for a reason that is the design: the reading is
                    // taken where it is ASKED for, or a child that answered and then parked would be
                    // described as it was at that moment, for ever.
                    child: None,
                });
                // The child has finished, so its branch goes to the queue, here rather than at the
                // thread's exit: a host child parks and does not leave this function until the daemon
                // closes its hub, so enqueueing on the way out would hold a finished branch out of the
                // queue. The answer being given IS the finish.
                self.enqueue_finished(&sub_id);
            }
        }
        let exit = serve_child(&mut sub, &sub_hub, &sub_id, turns);
        if exit == ChildExit::Parked {
            slot.mark_parked();
        }
        // How the wait ended, said here where every fact the row and the slot carry is still in hand.
        // The head's last row for a waiting child is the wait, and the child serves its later turns
        // after it: if the turn a job's ending woke answered, that row says *held* about a child that
        // has finished. And the wait cannot outlive the child's own ending - a slot left on it would
        // answer `task_result` with a wait about a child that is gone.
        if waiting.is_some() {
            match (slot.settled_status(), exit) {
                (Some(letibot_tools::builtins::task::TaskStatus::Done { answer, .. }), _) => {
                    let said = answer.lines().next().unwrap_or("").to_string();
                    publish("done", &said, Some(said.clone()));
                }
                // Nothing has settled and this is how the wait ended: it was STOPPED, and a wait is
                // not an answer.
                (None, _) if slot.was_killed() || exit == ChildExit::Stopped => {
                    slot.settle(letibot_tools::builtins::task::TaskStatus::Failed {
                        why: WAITING_WHEN_STOPPED.into(),
                    });
                }
                // Parked: nothing under it is alive, which is `park_refusal`'s own rule for the park,
                // so the job it waited on is not running here any more and the last word it gave over
                // that job is its answer.
                (None, ChildExit::Parked) => {
                    slot.settle(letibot_tools::builtins::task::TaskStatus::Done {
                        answer: slot.waiting_answer().unwrap_or_default(),
                        child: None,
                    });
                }
                // Closed: the daemon is going away, and the child is resumed into this tree by the
                // next one. The slot dies with this process, so there is nothing to write.
                _ => {}
            }
        }
        // And once more, because the turns after the answer can commit too. This child parked
        // only after serving every later turn, and the queue reads a branch's head once, at the
        // enqueue: without this call the work done after the answer is never put up for review.
        self.enqueue_finished(&sub_id);
        // Again for turns run after answering: a woken child's processes started after the answer settled its estate.
        // Goes on the parent's hub, where the head draws the child's row.
        let heir = self.heir();
        if let Some(said) = sub.end_the_estate(heir.as_deref(), self.registry.is_restarting()) {
            say_a_childs_estate(self.registry.get(&parent), &sub_id, &said);
        }
        // The hub closed, a stop arrived, or the child parked. Released here rather than when the harness drops,
        // and there is no placement sentence to add on the host, which `close_backend` says by returning `None`.
        let landed = sub.close_backend();
        Ok(match landed {
            Some(where_) => format!("{}\n\n[subagent placement] {where_}", reply.text),
            None => reply.text,
        })
    }
}

/// The intent diff at a turn boundary, or `None` when there is nothing to say, which is the common case and the
/// point. A free function because the choice is worth testing on its own. `prose` is opt-in: it can only fire on
/// a turn that ran nothing, so nothing widens by default, and the deterministic half needs no flag.
pub(crate) fn run_place(run: &letibot_tokencore::store::SubagentRun) -> String {
    crate::subagent_record::RecordedSpec::from_json(&run.spec_json)
        .ok()
        .and_then(|r| r.worktree)
        .map(|w| format!(", worktree `{}` on branch `{}`", w.path, w.branch))
        .unwrap_or_default()
}

/// Install the child's plugin host on the cell its runtime was built with, the one door hooks and
/// trap notices read. No parent host means no layers. The child's host is not ticked, so its
/// layers stay the bytes it was spawned with; hot reload is the parent's.
fn open_the_childs_plugins(parent: &HarnessTaskRunner, sub: &Harness, sub_id: &str) {
    let parent_host = parent
        .plugin_slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let inherited = match parent_host {
        Some(host) => crate::plugins::Inherited::of(&host),
        None => crate::plugins::Inherited::none(),
    };
    let host = crate::plugins::PluginHost::for_child(sub_id, sub.workspace(), inherited);
    *sub.plugin_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(host));
}

/// What a `brief_worktree` layer said about one child:
/// words appended to its brief, and the classes dropped from its seat. The drop is a [`Downgrade`],
/// which only ever unions denials - so a layer can take a tool from a child and never give it one.
pub(crate) struct BriefShape {
    pub(crate) brief_add: Option<String>,
    pub(crate) downgrade: Downgrade,
}

impl HarnessTaskRunner {
    /// This session's `brief_worktree` answer for a child it is about to open, or `None` when nobody
    /// answers or the child is in no worktree. The facts are the placement, the requested seat and
    /// the native brief the layer may add to.
    fn child_brief(
        &self,
        hub: &Arc<Hub>,
        spec: &letibot_tools::builtins::task::TaskSpec,
        deliverable: Option<&deliverable::Deliverable>,
    ) -> Option<BriefShape> {
        let d = deliverable?;
        let host = self
            .plugin_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        let input = letibot_plugin::brief::Input::new(
            letibot_plugin::brief::Place::new(
                &d.path,
                &d.branch,
                spec.worktree
                    .as_ref()
                    .map(|w| w.base_sha.clone())
                    .unwrap_or_default(),
            ),
            &spec.role,
            letibot_tools::builtins::task::worktree_brief(&d.path, &d.branch),
        );
        let answer = host.child_brief(hub, input)?;
        // The words the SDK admitted are the ones `Downgrade::parse` knows, so a refusal here is
        // impossible - and a refusal is *no narrowing* rather than a panic in a spawn.
        let downgrade = match Downgrade::parse(&answer.seat_drop.join(",")) {
            Ok(d) => d,
            Err(_) => Downgrade::none(),
        };
        Some(BriefShape {
            brief_add: answer.brief_add,
            downgrade,
        })
    }
}

#[cfg(test)]
pub(crate) fn steer_for_turn(
    ledger: &IntentLedger,
    prose: bool,
    turn_id: &str,
    items: &[TranscriptItem],
) -> Option<String> {
    steer_for_turn_over(ledger, prose, turn_id, items, None)
}

/// [`steer_for_turn`] with the seat's `todo_write` board when that is its plan tool:
/// one plan tool per seat, so the check reads the board the model actually holds.
pub(crate) fn steer_for_turn_over(
    ledger: &IntentLedger,
    prose: bool,
    turn_id: &str,
    items: &[TranscriptItem],
    plan: Option<intent_tools::ledger::Board>,
) -> Option<String> {
    if prose {
        intent_tools::close_the_turn_over(ledger, turn_id, items, plan)
    } else {
        ledger.reconcile(turn_id, "").steering_over(plan)
    }
}

#[cfg(test)]
mod subagent_model_tests {

    /// A declared local model seats a child. `provider` stays `None` because this IS the local path; what
    /// travels is `local`, which carries the address the child's config points at. The two cannot be collapsed,
    /// since `None` alone would mean the daemon's own server, a different box with a different window.
    #[test]
    fn a_declared_local_model_can_seat_a_subagent() {
        let f = providers(
            "a_declared_local_model_seats",
            "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\n\
             model = \"qwen-3.8-27b\"\nwindow = 57344\ntemperature = 0.7\n",
        );
        let m = super::subagent_model_in(Some(&f), "dense78", Some(Some(262_144)))
            .expect("a declared local model needs no key");
        assert_eq!(m.label, "dense78");
        assert!(m.provider.is_none(), "local, not metered");
        let local = m.local.expect("the declared model travels with the choice");
        assert_eq!(local.model, "qwen-3.8-27b");
        assert_eq!(local.url, "http://192.168.1.78:8082");
        assert_eq!(
            m.window,
            Some(57_344),
            "the BLOCK's window, never the parent's 262144 -- the same GGUF is served at \
             both sizes on this fleet and inheriting would run the child off the KV cache"
        );
    }

    /// A block that states no window leaves it `None` here, for the spawn path to
    /// measure off that server. Asserted because the alternative anybody would reach
    /// for -- inheriting the parent's -- is the bug.
    #[test]
    fn a_local_model_without_a_stated_window_does_not_inherit_the_parents() {
        let f = providers(
            "a_local_model_without_a_window",
            "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\nmodel = \"qwen-3.8-27b\"\n",
        );
        let m =
            super::subagent_model_in(Some(&f), "dense78", Some(Some(262_144))).expect("resolving");
        assert_eq!(
            m.window, None,
            "nobody has asked that server yet, and the parent's number is about another box"
        );
    }

    /// `window = ` is read, and a value that is not a token count is named rather than
    /// quietly leaving the child with no wall.
    #[test]
    fn a_stated_window_that_is_not_a_number_is_named() {
        let f = providers(
            "a_window_that_is_not_a_number",
            "[model.\"dense78\"]\nurl = \"http://192.168.1.78:8082\"\nwindow = \"big\"\n",
        );
        let fleet = letibot_provider::keys::local_models(Some(&f));
        assert_eq!(fleet.len(), 1);
        assert_eq!(fleet[0].profile.window, None);
        assert!(
            fleet[0]
                .profile
                .unknown
                .iter()
                .any(|u| u.contains("window")),
            "{:?}",
            fleet[0].profile.unknown
        );
    }

    /// The project's parameters reach the child, and its window does not come from them: the five samplers land
    /// on the config the child is built from, replacing what it would have inherited, and `context_window` is not
    /// touched, because a child's room is the number the box answering it reported.
    #[test]
    fn the_project_parameters_reach_the_child_and_the_window_is_not_taken_from_them() {
        // A child's config as the spawn builds it: the daemon's greedy literal in force and
        // the wall the server reported for the model this child actually runs on.
        let mut sub_cfg = Config::for_this_box("/tmp");
        sub_cfg.sampling = serde_json::json!({"temperature": 0.0, "top_k": 1, "seed": 7});
        sub_cfg.context_window = Some(57_344);

        let dir = std::env::temp_dir().join(format!("letibot-leticode-sub-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch");
        let path = dir.join(crate::leticode_config::FILE_NAME);
        std::fs::write(&path, "[roles.coder]\ntemperature = 1.0\n").expect("write");
        let leticode =
            crate::leticode_config::LeticodeConfig::load(&path).expect("a role's samplers");

        apply_spawn_parameters(&mut sub_cfg, &leticode, "coder");

        assert_eq!(
            sub_cfg.sampling["temperature"], 1.0,
            "the seat's own number"
        );
        assert_eq!(
            sub_cfg.sampling["top_p"], 0.8,
            "over the operator's dense78 set, key by key"
        );
        assert_eq!(sub_cfg.sampling["top_k"], 20.0);
        assert_eq!(
            sub_cfg.sampling["min_p"], 0.0,
            "and a min_p SET to zero is not absent"
        );
        assert_eq!(sub_cfg.sampling["presence_penalty"], 1.5);
        assert_eq!(
            sub_cfg.sampling["seed"],
            serde_json::Value::Null,
            "the daemon's greedy literal is replaced rather than merged under -- a profile that \
             named `temperature` must not keep `top_k = 1` from the built-in"
        );
        assert_eq!(
            sub_cfg.context_window,
            Some(57_344),
            "the wall is the box's, never dense78's: *\"we dont have the same context limit as \
             with dense obviously\"*"
        );

        // And the file has no way to say otherwise: a role table carrying a window is refused
        // where it is read, so there is no path by which a number from the profile could
        // reach the field asserted just above.
        std::fs::write(&path, "[roles.coder]\nwindow = 262144\n").expect("write");
        let why = crate::leticode_config::LeticodeConfig::load(&path)
            .expect_err("a window in a role's table is refused");
        assert!(why.contains("window"), "named: {why}");
    }

    fn providers(tag: &str, body: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("letibot-sub-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&d).expect("scratch");
        let f = d.join("providers.toml");
        std::fs::write(&f, body).expect("write");
        f
    }
    use super::*;

    /// `local` is the daemon's own server and needs no key - the deepseek→local half of
    /// the operator's ask, and the half that could never fail for a missing credential.
    #[test]
    fn local_resolves_to_no_provider_and_the_servers_own_window() {
        let m = subagent_model("local", Some(Some(262_144))).expect("local needs no key");
        assert_eq!(m.label, "local");
        assert!(m.provider.is_none(), "local is the daemon's own server");
        assert_eq!(
            m.window,
            Some(262_144),
            "the child on the local server plans against the SERVER's window, not the \
             cloud model's the parent was carrying"
        );
        // A session that never switched away has no remembered server window, and `None`
        // is *nobody measured one* rather than the parent's cloud number.
        let unknown = subagent_model("local", None).expect("still local");
        assert_eq!(unknown.window, None);
    }

    /// A name neither `/models` nor the catalogue knows is refused, and nothing is
    /// spawned - with the sentence naming `local` and the verb that lists providers, so
    /// the model can correct itself rather than guess.
    #[test]
    fn an_unknown_provider_is_refused_by_name_with_the_fix() {
        let err = subagent_model("definitely-not-a-provider", None)
            .expect_err("an unknown provider must not resolve");
        let said = err.join(" | ");
        assert!(said.contains("definitely-not-a-provider"), "{said}");
        assert!(said.contains("/models"), "{said}");
    }

    /// The other direction: a cloud model on a child, resolved through the door `/models` uses. Guarded on the
    /// box actually holding the key, since a test that invented one would assert the catalogue and not the
    /// resolver, and skipping is said out loud rather than passed off as green.
    #[test]
    fn a_cloud_model_resolves_when_the_box_holds_its_key() {
        // Both reads resolve the key through `$HOME` and `$XDG_CONFIG_HOME`: held still, or a test
        // that moves them makes the second read disagree with the first.
        let _env = letibot_testenv::EnvGuard::lock();
        let has = letibot_provider::Preset::parse("deepseek")
            .ok()
            .is_some_and(|p| letibot_provider::keys::resolve(p, None, None).is_ok());
        let Some(_) = letibot_tokencore::apparatus::present(
            "a deepseek key on this box (the resolver's cloud arm cannot be exercised without one)",
            has,
        ) else {
            return;
        };
        let m = subagent_model("deepseek/deepseek-flash", None).expect("the key is held");
        assert_eq!(m.label, "deepseek/deepseek-flash");
        assert!(m.provider.is_some(), "a cloud child carries its provider");
        assert_eq!(
            m.provider.as_ref().and_then(|p| p.model.clone()).as_deref(),
            Some("deepseek-flash")
        );
        // A bare provider takes the preset's default model, the same rule `/models
        // PROVIDER` follows - one resolver, so the child and the session cannot disagree
        // about what a bare name means.
        let bare = subagent_model("deepseek", None).expect("the key is held");
        assert!(bare.label.starts_with("deepseek/"), "{}", bare.label);
    }

    /// A config key is ONE string, resolved by the same rule the command line and `/models` follow:
    /// `subagent_model = "deepseek"` is the door AND the model it sends, so a child is never
    /// spawned on a model id that is a provider's name. The catalogue is a fixture file.
    #[test]
    fn a_bare_config_key_resolves_like_the_command_line() {
        let dir = std::env::temp_dir().join(format!(
            "harnessd-child-model-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cat = dir.join("models.json");
        // A window wider than the vendored floor's, which `load` merges under any file, so the
        // rule cannot be decided by the snapshot's own models instead of this fixture's.
        std::fs::write(
            &cat,
            r#"{"deepseek":{"models":{
                "deepseek-flash":{"limit":{"context":8000000},"cost":{"input":0.15,"output":0.6}},
                "deepseek-v4-pro":{"limit":{"context":4000000},"cost":{"input":0.66,"output":1.98}}}}}}"#,
        )
        .unwrap();
        let file = dir.join("providers.toml");
        std::fs::write(&file, "[deepseek]\nkey = \"sk-probe\"\n").unwrap();
        let mut env = letibot_testenv::EnvGuard::lock();
        env.set("LETIBOT_MODELS_JSON", &cat);
        let m = subagent_model_in(Some(&file), "deepseek", None).expect("the fixture's key");
        assert_eq!(m.label, "deepseek/deepseek-flash");
        assert_eq!(
            m.provider.as_ref().and_then(|p| p.model.clone()).as_deref(),
            Some("deepseek-flash")
        );
        // And the door's own `model` line is the operator's word for what a bare name sends.
        std::fs::write(
            &file,
            "[deepseek]\nkey = \"sk-probe\"\nmodel = \"deepseek-v4-pro\"\n",
        )
        .unwrap();
        let m = subagent_model_in(Some(&file), "deepseek", None).expect("the fixture's key");
        assert_eq!(m.label, "deepseek/deepseek-v4-pro");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A child nobody can give a window to is refused, by name, rather than run unbounded: the failure is three
    /// children whose wall came from the parent's cloud window while the server answering them held 256k, so
    /// nothing compacted. `None` and `Some(None)` are the same answer and both are refused.
    #[test]
    fn a_child_with_no_window_at_all_is_refused_by_name() {
        for unknown in [Some(None), None] {
            let why = child_window_refusal("local", unknown, None).expect("no window is a refusal");
            assert!(why.contains("`local`"), "names the model: {why}");
            assert!(why.contains("no window"), "says what is wrong: {why}");
            assert!(why.contains("/models"), "and the knob: {why}");
            assert!(
                !why.contains("nearest"),
                "and guesses nothing when there is nothing to guess: {why}"
            );
        }
        assert!(
            child_window_refusal("local", Some(Some(262_144)), None).is_none(),
            "the server's own window is a child with a wall, so it is spawned"
        );
        assert!(
            child_window_refusal("deepseek/deepseek-flash", Some(Some(1_000_000)), None).is_none()
        );
    }

    /// The refusal for a model nobody can name a window for carries the nearest name this door does
    /// carry: `task model="deepseek/deepseek-chat"` was refused with nothing to try next (R508,
    /// mac1 #4491), and the model's next move was another guess. `nearest_named` is the door
    /// `/models` resolves against, so the suggestion is a name `/models` takes.
    #[test]
    fn a_window_refusal_suggests_the_nearest_model_the_door_carries() {
        let d = std::env::temp_dir().join(format!(
            "letibot-nearest-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&d).expect("scratch");
        let cat = d.join("models.json");
        std::fs::write(
            &cat,
            r#"{"probe":{"models":{
                "probe-flash":{"limit":{"context":8000000}},
                "probe-pro":{"limit":{"context":4000000}}}}}"#,
        )
        .expect("a catalogue");
        let file = d.join("providers.toml");
        std::fs::write(
            &file,
            "[provider.probe]\nprotocol = \"chat-completions\"\n\
             url = \"https://probe.invalid/v1\"\nmodel = \"probe-pro\"\n\
             catalogue = \"probe\"\nkey = \"sk-t\"\n",
        )
        .expect("a providers file");
        // The catalogue is READ here rather than loaded from the box: `Catalogue::load` reads the
        // process's own override, which every test in this binary moves.
        let cat =
            letibot_provider::catalogue::Catalogue::read(&cat).expect("the fixture's catalogue");

        let near = nearest_named("probe/probe-flsh", Some(&file), &cat);
        assert_eq!(near.as_deref(), Some("probe/probe-flash"));
        let why = child_window_refusal("probe/probe-flsh", Some(None), near.as_deref())
            .expect("no window is a refusal");
        assert!(
            why.contains("the nearest name this door carries here is `probe/probe-flash`"),
            "and names it: {why}"
        );
        // A door the catalogue does not answer, and `local`, suggest nothing at all.
        assert_eq!(
            nearest_named("nothing/probe-flash", Some(&file), &cat),
            None
        );
        assert_eq!(nearest_named("local", Some(&file), &cat), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The parent's window is the child's only on the parent's own model, so the refusal stays the width of the
    /// defect. A `local` child of a `local` session is the same server, and a child named for the parent's
    /// provider and model is the parent's number. A child on a different model must never inherit it.
    #[test]
    fn the_parents_window_is_the_childs_only_on_the_parents_own_model() {
        use crate::config::ProviderConfig;
        assert!(
            runs_on_the_parents_model(&None, &None),
            "one server, both local"
        );
        let ds = |model: &str| {
            Some(ProviderConfig {
                name: "deepseek".into(),
                model: Some(model.into()),
                ..Default::default()
            })
        };
        assert!(
            runs_on_the_parents_model(&ds("deepseek-flash"), &ds("deepseek-flash")),
            "same provider and model: the parent's stated number is the child's"
        );
        assert!(
            !runs_on_the_parents_model(&ds("deepseek-chat"), &ds("deepseek-flash")),
            "a different model's window is not the parent's to give"
        );
        assert!(
            !runs_on_the_parents_model(&None, &ds("deepseek-flash")),
            "THE DEFECT: a local child of a cloud session never inherits the cloud window"
        );
        assert!(!runs_on_the_parents_model(&ds("deepseek-flash"), &None));
    }

    /// The order a spawn's model is chosen in, which is a promise to the operator: a `model:` on the
    /// call wins, then what they chose for this session's subagents (`/models NAME --subagents`),
    /// then the role's `[roles.<seat>] model`. The session's choice is the operator's word and sits
    /// above the tree's, because a scope a config silently overrode is one nobody could aim.
    #[test]
    fn a_spawn_takes_the_calls_model_then_the_sessions_then_the_roles() {
        // The call's own word wins over everything.
        assert_eq!(
            spawn_model_named(
                Some("deepseek/deepseek-pro"),
                Some("local"),
                Some("glm/glm-5.4")
            ),
            Some("deepseek/deepseek-pro")
        );
        // With no `model:` on the call, the session's choice is what a spawn takes - NOT the role's,
        // which is the tree's own word and is what the choice exists to override.
        assert_eq!(
            spawn_model_named(None, Some("local"), Some("glm/glm-5.4")),
            Some("local"),
            "THE DEFECT: a session's choice for its subagents overridden by `[roles.<seat>] model`"
        );
        // A session that never chose keeps the tree's behaviour: the role's, if the tree names one.
        assert_eq!(
            spawn_model_named(None, None, Some("glm/glm-5.4")),
            Some("glm/glm-5.4")
        );
        // And with nothing named anywhere, `None` is *nobody named one*, which the spawn answers by
        // inheriting its parent's live model - not by picking a model of its own.
        assert_eq!(spawn_model_named(None, None, None), None);
    }

    /// The stored spelling is what a spawn reads back: `target()` is the one rule the record, the
    /// line a child is told and the settings row all go through, so a session's choice of `local`
    /// reads `local` and a door's reads `door/model`.
    #[test]
    fn a_choice_is_recorded_in_the_spelling_a_spawn_reads() {
        use crate::slash::ModelChoice;
        assert_eq!(ModelChoice::OwnServer.target(), "local");
        assert_eq!(
            ModelChoice::Metered(crate::config::ProviderConfig {
                name: "deepseek".into(),
                model: Some("deepseek-flash".into()),
                ..Default::default()
            })
            .target(),
            "deepseek/deepseek-flash"
        );
        // A door named without its model: the stored word is the door, and a spawn resolves its
        // default, exactly as `/models door` does.
        assert_eq!(
            ModelChoice::Metered(crate::config::ProviderConfig {
                name: "deepseek".into(),
                model: None,
                ..Default::default()
            })
            .target(),
            "deepseek"
        );
    }
}

#[cfg(test)]
mod opening_kill_tests {
    use super::*;
    use letibot_tools::builtins::task::{TaskRunner as _, TaskSpec, TaskStatus};

    /// A runner over this box's vocabulary and a temp store, or `None` when the box has none.
    fn runner(dir: &std::path::Path) -> Option<HarnessTaskRunner> {
        let gguf = crate::vocab_gguf()?;
        let mut cfg = Config::for_this_box(dir);
        cfg.vocab_gguf = Some(gguf);
        cfg.store = Some(dir.join("sessions.db"));
        cfg.session_id = "s-parent".into();
        cfg.http_retries = 0;
        let parts = Parts::load(&cfg).expect("the vocabulary must load");
        let registry = letibot_sessionlog::registry::Registry::new();
        Some(HarnessTaskRunner::for_enqueue(
            &parts,
            cfg,
            registry,
            Vec::new(),
        ))
    }

    /// The merge queue kills a reviewer whose row moved before the child registered.
    /// The kill is recorded on the slot, and the spawn reads it and ends with no turn run.
    #[test]
    fn a_kill_between_spawn_and_registration_ends_the_child_with_no_turn() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-opening-kill-{}-{}",
            std::process::id(),
            letibot_sessionlog::registry::now_ms()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let Some(runner) = runner(&dir) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        // The state `start` leaves: a slot and an announced spawn, no session yet.
        let handle = "s-parent-sub-opening".to_string();
        let slot = Arc::new(TaskSlot::new("s-parent"));
        runner
            .slots
            .lock()
            .expect("task slots")
            .push((handle.clone(), slot.clone()));
        runner.registry.announce_spawn(&handle);

        let said = runner
            .kill(&handle)
            .expect("a child still opening can be stopped");
        assert!(said.contains("still opening"), "{said}");
        assert!(
            slot.was_killed(),
            "the stop is recorded where the spawn reads it"
        );

        // The spawn's thread reaching its body after the kill: nothing is placed or opened.
        let ran = runner.run_to_completion(
            &handle,
            "review this branch",
            &TaskSpec::default(),
            &slot,
            &mut |_| {},
            None,
        );
        assert_eq!(ran, Err(STOPPED_BEFORE_ITS_TURN.to_string()));
        assert!(runner.registry.get(&handle).is_none(), "no session opened");
        finish_child_thread(&slot, ran, &runner.registry);
        runner.registry.spawn_settled(&handle);
        slot.mark_exited();
        match runner.collect(&handle, std::time::Duration::ZERO) {
            TaskStatus::Failed { why } => assert!(why.contains("before its first turn"), "{why}"),
            other => panic!("a child stopped while opening reads {other:?}"),
        }

        // Once its thread has ended a kill is refused as before, not reported as a stop.
        assert!(runner.kill(&handle).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
