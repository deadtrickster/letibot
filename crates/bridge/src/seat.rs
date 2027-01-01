//! A Claude Code seat's todo board, waits and idle nag, held by the bridge because no daemon serves
//! a seat (`docs/seat-todo.md`). Types and schedule are `letibot_tools::builtins::todo`'s and
//! `TodoNagClock`'s, so both sides agree.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use letibot_tokencore::store::{JobRecord, OwnerRow, Store, TodoItem, TodoNeed, TodoStatus};
use letibot_tools::builtins::jobs::{Found, JobLookup, JobTable, SeatTasks, TASK_ID_SHAPE};
use letibot_tools::builtins::todo::{
    Board, Boards, ChildSessions, ChildTodos, RunningChild, RunningJobs, TodoBoard, TodoNagClock,
    TodoWriteTool, board_of, check_names_no_act, job_ended_words, resolved_waits_note,
    the_plan_as_checked, unfinished_plan, wait_ended,
};
use letibot_tools::exec::procs;
use letibot_tools::lifecycle::{ClosingSoon, Stall, human_millis, now_ms};
use letibot_tools::runtime::Invocation;
use serde_json::{Value, json};

use crate::head::{Head, State, Turn};
use crate::package_age::Ledger;
use crate::push::Outbox;
use crate::seat_jobs::SeatJobs;

/// How long the seat sits quiet before the plan check comes due: the session's own window
/// (`TODO_NAG_AFTER`), because a seat that has not called a tool is as idle as a turn that ended.
pub const NAG_AFTER: Duration = Duration::from_secs(60);

/// How often the watcher reads the board and the packages. Not the window: the nag is still once
/// per change, and this is only how long a change or a deadline may sit unseen.
const PASS: Duration = Duration::from_millis(250);

/// How often the watcher reads ANOTHER board for the waits that name one. Not the pass: a store read
/// per 250 ms is a connection per second for a note that can wait one.
const SWEEP: Duration = Duration::from_secs(1);

/// A package's turn as this seat has watched it: when it went to work, and the last thing it said.
struct Working {
    since: Instant,
    last_seq: u64,
    last_change: Instant,
}

/// One seat's board. `Bridge` owns one, lazily, and hands its `Arc` to every call that needs it.
pub struct Seat {
    /// The handle the seat speaks as and the nag is addressed from: `cc@<project>`. Display only -
    /// nothing stored is keyed on it, because it is minted at connect and may differ next time.
    handle: String,
    /// The seat's stable id (`<host>/cc-<session>`): what its board is stored under. A reconnect
    /// under another handle is the same seat, and a wait naming the id finds the board either way.
    id: String,
    board: Arc<TodoBoard>,
    clock: Mutex<TodoNagClock>,
    /// When the seat last called a tool. The seat's turn is over at that instant, so the window is
    /// measured from here and a call postpones a check the seat could not have answered yet.
    active: Mutex<Instant>,
    /// A tool call since the last pass: re-arm from `active`, even if the board did not move.
    dirty: AtomicBool,
    /// Each held head's turn, by session id.
    working: Mutex<HashMap<String, Working>>,
    /// The store the board is written to and read from, and where its last write left it.
    store: PathBuf,
    /// The bridge's packages, shared and not copied: a head held later is a package here at once.
    heads: Arc<Mutex<HashMap<String, Arc<Head>>>>,
    /// The age of each package THIS BRIDGE opened: the items it has taken and when the package last
    /// turned or pushed. Shared with [`crate::tools::Bridge`], which is where an item is handed out;
    /// this is where the clock is read and the stall is said.
    package_age: Arc<Ledger>,
    /// The folder this seat's project is, for the one wait that names ANOTHER board: a bridge names
    /// a project by the folder in its own handle, and the store's project file is keyed by the path.
    folder: Option<PathBuf>,
    /// This seat's OWN jobs (`seat_job_start`), which no daemon runs: the bridge does, and the
    /// store keeps their rows under the seat's handle.
    jobs: Arc<SeatJobs>,
    /// The background tasks of the seat's OWN tool that rows wait on, by the seat's word: a Claude
    /// Code session's `b…` and `k…`, which nothing here can see run or end. Kept for this process
    /// alone - a restarted bridge has lost them, and their rows are the check's again.
    tasks: Arc<Mutex<SeatTasks>>,
    /// The letibot session whose engine this bridge runs in, and its job rows as last read: the
    /// daemon sees Claude Code's background tasks start and end, and writes them there.
    session: Option<String>,
    session_jobs: Mutex<Vec<JobRecord>>,
    /// The seat's channel: the nags and its own jobs' endings, kept so a client that reconnects is
    /// told what it missed. Created by the first [`Seat::watch`].
    outbox: Mutex<Option<Arc<Outbox>>>,
    /// The monitor's half of a nag: the log a waiting `todo-wait` reports from, and the claim that
    /// says whether one is there. A channel frame is what a client without the channels flag drops.
    nag: crate::seat_nag::Nag,
    /// How many notes this seat has pushed. A nag is said again on the ladder, so its outbox key
    /// has to be new every time - the plan key would silence its own repeat.
    notes: AtomicU64,
}

impl Seat {
    /// A seat that speaks as `handle` and writes its board under `id`, read from `store` and checked
    /// against `heads`. A board this seat left under its handle before it wrote ids is moved to the
    /// id here, at connect: losing it would lose a live plan on the upgrade.
    pub fn new(
        handle: impl Into<String>,
        id: impl Into<String>,
        store: impl Into<PathBuf>,
        heads: Arc<Mutex<HashMap<String, Arc<Head>>>>,
    ) -> Seat {
        let handle = handle.into();
        let id = id.into();
        let store = store.into();
        moved(&store, &handle, &id);
        let board = TodoBoard::new(load(&store, &id));
        let jobs = SeatJobs::new(
            handle.clone(),
            store.clone(),
            crate::daemon::rundir().join(format!(
                "{}.seat-jobs-{}",
                crate::daemon::key(store.parent().unwrap_or(&store)),
                handle.replace(['/', '@', ':'], "-")
            )),
        );
        SeatJobs::reap_in_background(&jobs);
        let nag = crate::seat_nag::for_seat(&store, &handle);
        Seat {
            handle,
            id,
            board: Arc::new(board),
            clock: Mutex::new(TodoNagClock::with_window(NAG_AFTER).keyed_by_plan()),
            active: Mutex::new(Instant::now()),
            dirty: AtomicBool::new(true),
            working: Mutex::new(HashMap::new()),
            store,
            heads,
            package_age: Arc::new(Ledger::new()),
            folder: None,
            jobs,
            tasks: Arc::new(Mutex::new(SeatTasks::default())),
            session: None,
            session_jobs: Mutex::new(Vec::new()),
            outbox: Mutex::new(None),
            nag,
            notes: AtomicU64::new(0),
        }
    }

    /// This seat's own jobs: the handle `seat_job_start` answered is `wait_on`'s `job`, and the
    /// listing is `seat_jobs`.
    pub fn jobs(&self) -> &Arc<SeatJobs> {
        &self.jobs
    }

    /// A seat whose window is shorter than a minute - the tests' door, and `set_window`'s reason:
    /// driving the schedule has to be possible without sleeping through the window it pins.
    pub fn with_window(mut self, window: Duration) -> Seat {
        self.clock = Mutex::new(TodoNagClock::with_window(window).keyed_by_plan());
        self
    }

    /// The folder this seat's project is, for a `todo` wait on another board and for the store's
    /// project file. Without it a wait on a session's board is refused by name rather than guessed.
    pub fn with_folder(mut self, folder: impl Into<PathBuf>) -> Seat {
        self.folder = Some(folder.into());
        self
    }

    /// The session this bridge speaks for, whose Claude Code tasks a `job` wait may name.
    pub fn speaking_for(mut self, session: Option<String>) -> Seat {
        self.session = session;
        self
    }

    /// The bridge's own package ledger, so the seat that watches the turns is the one that owns the
    /// clock: `leticode_start` writes into it, this seat reads it, and a cap refusal is said by the
    /// door that holds it.
    pub fn with_packages(mut self, packages: Arc<Ledger>) -> Seat {
        self.package_age = packages;
        self
    }

    /// Read the session's job rows again. A store that does not answer leaves the last reading:
    /// an absence is not an ending.
    fn read_session_jobs(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let read = crate::store::open_read(&self.store, "job", self.folder.as_deref())
            .and_then(|s| s.jobs(session).map_err(|e| e.to_string()));
        if let Ok(rows) = read {
            *self.session_jobs.lock().unwrap_or_else(|e| e.into_inner()) = rows;
        }
    }

    fn session_jobs(&self) -> Vec<JobRecord> {
        self.session_jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Another board as this seat reads it, opened per call and read-only: the store is the daemon's
    /// file, and a bridge that made one would be a second writer. The words this seat's own handle
    /// is built from are what makes two boards the same project.
    fn boards(&self) -> SeatBoards {
        SeatBoards {
            path: self.store.clone(),
            folder: self.folder.clone(),
            words: crate::rooms::letibot_room_words(&self.handle),
        }
    }

    pub fn handle(&self) -> &str {
        &self.handle
    }

    /// The id this seat writes under: what a `todo` wait on this seat's board must name, and what
    /// the board's own answer says its seat is.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The board as it stands, in the shape the store holds it.
    pub fn rows(&self) -> Vec<TodoItem> {
        self.board.snapshot()
    }

    /// The newest row this seat's board has in progress, in its own words: the one line a peer is
    /// told the seat is on. New rows are appended, so the newest is the last in board order.
    /// Empty when nothing is in progress.
    pub fn in_progress_row(&self) -> String {
        self.rows()
            .into_iter()
            .rev()
            .find(|r| matches!(r.status, TodoStatus::InProgress))
            .map(|r| r.content)
            .unwrap_or_default()
    }

    /// The board as a tool answers it: every row with its waits, and the version they last moved at.
    pub fn board_json(&self) -> Value {
        json!({
            "seat": self.id,
            "rows": self.board.snapshot(),
            "version": self.board.version(),
        })
    }

    /// The board as the `todos` read answers it by DEFAULT: the rows that are work — open,
    /// waiting, postponed — with their waits. Finished rows are the board's history, and reading
    /// the whole board back per call is what made `todo_write` burn context on a long plan;
    /// `{"all": true}` reaches the history through [`Seat::board_json`].
    pub fn board_json_open(&self) -> Value {
        let rows: Vec<TodoItem> = self
            .board
            .snapshot()
            .into_iter()
            .filter(|r| !matches!(r.status, TodoStatus::Completed | TodoStatus::Cancelled))
            .collect();
        json!({
            "seat": self.id,
            "rows": rows,
            "version": self.board.version(),
        })
    }

    /// The seat called a tool: it is not idle, and a deadline already set moves to the end of the
    /// window from here. What this does NOT do is forget a notice already delivered - a seat that
    /// answers by calling a tool and changing nothing has not changed the plan.
    pub fn touch(&self) {
        *self.active.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// `todo_write`, run through the session's own tool so the refusals, the row bounds, the
    /// `wait_on` shapes and the reply are the ones a leitcode session gets.
    pub fn write(&self, args: &Value) -> Result<Value, String> {
        let tool = TodoWriteTool::with_children(
            self.board.clone(),
            Arc::new(Packages {
                heads: self.heads.clone(),
            }),
        )
        // The store's half: a row that waits on another board - a session's of this project - is
        // read in the call that writes it, so an unknown name is refused rather than stored.
        .with_boards(Arc::new(self.boards()));
        self.read_session_jobs();
        let jobs = self.open_jobs();
        let invocation = tool.write(args, Some(&jobs));
        self.settled(invocation)
    }

    /// Take every `todo` wait off this board whose row on ANOTHER board is finished, struck off or
    /// gone, and say how each ended. The seat's half of the daemon's wait sweep: a seat has no
    /// daemon and no idle turn of its own, so its watcher is where a freed wait is noticed.
    fn free_waits(&self) -> Option<String> {
        self.read_session_jobs();
        let session_jobs = self.session_jobs();
        let held = |row: &TodoItem| {
            !matches!(row.status, TodoStatus::Completed | TodoStatus::Cancelled)
                && row.needs.iter().any(|n| {
                    matches!(
                        n,
                        TodoNeed::Todo { .. } | TodoNeed::Queue { .. } | TodoNeed::Placement { .. }
                    ) || matches!(n, TodoNeed::Job { .. } if !session_jobs.is_empty())
                })
        };
        if !self.board.snapshot().iter().any(held) {
            return None;
        }
        let boards = self.boards();
        let mut read: std::collections::BTreeMap<String, Result<Board, String>> =
            std::collections::BTreeMap::new();
        // The queue rows this pass found LANDED, as the sentence's three parts: their todos are
        // closed in the SAME write the edges come off, inside the closure below.
        let landing: Mutex<Vec<(String, String, String)>> = Mutex::new(Vec::new());
        let mut closed: Vec<String> = Vec::new();
        let resolved = self.board.resolve_waits(
            |need| match need {
                TodoNeed::Todo { seat, content } => {
                    let board = read
                        .entry(seat.clone())
                        .or_insert_with(|| boards.board_of(seat));
                    match board {
                        // A board that cannot be read is NO answer: an absence is not an ending.
                        Ok(Board::Rows(rows)) => wait_ended(rows, seat, content),
                        Ok(Board::Unknown(_)) => Some(format!("{seat}'s board is gone")),
                        Err(_) => None,
                    }
                }
                // A merge-queue row: a LANDED row closes the todo it waits on (one sentence), and a
                // row that ended without landing frees the wait and leaves the todo open, with the
                // reason.
                TodoNeed::Queue { id } => {
                    let store = opened(&self.store).ok()?;
                    let row = crate::queue::merge_row_of(&store, id)?;
                    use letibot_tokencore::store::MergeState;
                    match row.state {
                        MergeState::Landed | MergeState::LandedLocal => {
                            let at = row.landed_sha.clone().unwrap_or_default();
                            let at: String = at.chars().take(10).collect();
                            landing.lock().unwrap_or_else(|e| e.into_inner()).push((
                                row.branch.clone(),
                                row.target.clone(),
                                at,
                            ));
                            Some("the queue row landed".to_string())
                        }
                        s if s.is_open() => None,
                        s => {
                            let why = row.evidence.lines().next().unwrap_or_default().trim();
                            Some(format!(
                                "the queue row `{id}` ended `{}` without landing: {why}",
                                s.as_str()
                            ))
                        }
                    }
                }
                // A task of Claude Code's own that the daemon saw end.
                TodoNeed::Job { handle } => session_jobs
                    .iter()
                    .find(|j| &j.handle == handle && j.state != "running")
                    .map(|j| job_ended_words(handle, Some(&j.state), None)),
                // A queued start whose follower is gone (a bridge restart): asked once per sweep.
                TodoNeed::Placement { id, .. } => {
                    use crate::placement::{Asked, by_hold, socket};
                    match by_hold(&socket(), id) {
                        Asked::Queued(_) => None,
                        Asked::Placed(a) => Some(format!(
                            "placement {id} is placed: {}. Call `leticode_start` with `hold: \
                             \"{id}\"` and the same worktree and brief to start it",
                            a.line
                        )),
                        Asked::Refused(why) | Asked::Away(why) => {
                            Some(format!("placement {id} ended: {why}"))
                        }
                    }
                }
                _ => None,
            },
            |r| {
                // The landed rows close their todos here, in the same write: the seat has no
                // daemon's sweep, and a board that kept a row waiting on a branch that is on main
                // would nag for work already done.
                let landings = landing.lock().unwrap_or_else(|e| e.into_inner());
                if landings.is_empty() {
                    return None;
                }
                for (branch, target, at) in landings.iter() {
                    for content in &r.rows {
                        closed.push(format!(
                            "{branch} landed on {target} at {at}; todo '{content}' closed"
                        ));
                    }
                }
                Some(TodoStatus::Completed)
            },
        );
        let ended: Vec<String> = resolved
            .iter()
            .map(|r| r.handle.clone())
            .filter(|h| session_jobs.iter().any(|j| &j.handle == h))
            .collect();
        if !ended.is_empty() {
            self.tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .end(&ended);
            let _ = self.persisted(json!({}));
        }
        let note = (!resolved.is_empty()).then(|| resolved_waits_note(&resolved));
        if !closed.is_empty() {
            let _ = self.persisted(json!({}));
            let said = closed.join("\n");
            return Some(match note {
                Some(n) => format!("{n}\n{said}"),
                None => said,
            });
        }
        note
    }

    /// A `needs` start queued at the placement service: one row of the seat's own, waiting on the
    /// hold. Its words are the row's address for the notes that follow.
    pub fn placement_queued(&self, hold: &str, words: &str, position: usize) -> Value {
        self.board.upsert_model(&[(
            words.to_string(),
            TodoStatus::Pending,
            vec![TodoNeed::Placement {
                id: hold.to_string(),
                door: String::new(),
                host: String::new(),
                position,
            }],
        )]);
        self.persisted(json!({ "row": words }))
    }

    /// Take the hold's wait off its rows and say `text` once: the hold was placed, or it ended.
    pub fn placement_freed(&self, hold: &str, text: &str) -> Vec<String> {
        let freed = self.board.resolve_waits(
            |need| match need {
                TodoNeed::Placement { id, .. } if id == hold => Some(text.to_string()),
                _ => None,
            },
            |_| None,
        );
        let rows: Vec<String> = freed.into_iter().flat_map(|r| r.rows).collect();
        // Said only by whoever took the wait off: the sweep and the follower may both look.
        if !rows.is_empty() {
            let _ = self.persisted(json!({}));
            self.say(text);
        }
        rows
    }

    /// The start ran: each row that waited on the hold now waits on the session.
    pub fn placement_started(&self, hold: &str, session: &str) {
        let rows = self.placement_freed(hold, &format!("placement {hold} started as {session}"));
        for content in rows {
            let _ = self.board.attach(
                &content,
                TodoNeed::Child {
                    id: session.to_string(),
                },
            );
        }
        let _ = self.persisted(json!({}));
    }

    /// A package of this seat's that has taken no turn and made no push for
    /// [`letibot_tools::lifecycle::PACKAGE_SILENCE_ALERT_MS`]: ONE row on the seat's own board,
    /// waiting on the operator, and one note saying it is there.
    ///
    /// A row and not a room post because a package's seat has no room of its own to post to: the
    /// operator's card is the only door from here to a person. And one per episode by construction -
    /// [`Ledger::take_stalls`] has already written down the `due_ms` it handed over, so the same
    /// silence read again is not said again, while a turn or a push arms the next one as a new row.
    pub fn package_stalled(&self, session: &str, stall: &Stall) {
        let words = format!("`{session}` has gone silent: {}", stall.words());
        self.board.upsert_model(&[(
            words.clone(),
            TodoStatus::Pending,
            vec![TodoNeed::Operator {
                question: format!(
                    "`{session}`: {}. Is its work still wanted, or is it done and to be closed?",
                    stall.words()
                ),
                options: vec![
                    "Still wanted: send it another item".to_string(),
                    "Done: close it".to_string(),
                    "Leave it as it is".to_string(),
                ],
            }],
        )]);
        let _ = self.persisted(json!({ "row": words }));
        self.say(&format!(
            "{session} has gone silent - {} - and a row on your board asks what it is waiting for",
            stall.words()
        ));
    }

    /// The owner rows of the packages this seat opened, as the store holds them. A package with no
    /// row - one the store has never heard of - is not in the list, and a store that will not open
    /// answers nothing at all rather than a warning about everything.
    fn package_rows(&self) -> Vec<OwnerRow> {
        let sessions = self.package_age.sessions();
        if sessions.is_empty() {
            return Vec::new();
        }
        let Ok(store) = opened(&self.store) else {
            return Vec::new();
        };
        sessions
            .iter()
            .filter_map(|s| store.owner(s).ok().flatten())
            .collect()
    }

    /// A package of this seat's whose hard bound is inside the lead: say it, once per instant.
    /// The reaper is the one that closes, and it closes an owner that is not working; this is the
    /// word said before it, which is what makes the bound a backstop rather than an ambush.
    fn warn_closing_soon(&self) {
        let rows = self.package_rows();
        if rows.is_empty() {
            return;
        }
        for (session, soon) in self.package_age.take_closing_soon(&rows, now_ms()) {
            self.package_closing_soon(&session, &soon);
        }
    }

    /// A package of this seat's at its hard bound: ONE row on the seat's own board, waiting on the
    /// operator, and one note saying it is there - the same shape as [`Seat::package_stalled`],
    /// for the same reason: a package's seat has no room of its own, and the operator's card is the
    /// only door from here to a person.
    pub fn package_closing_soon(&self, session: &str, soon: &ClosingSoon) {
        // Past its instant means the reaper looked and left it open, because a turn, a job or a
        // watch was running. That is worth saying too - the bound is spent, and the next idle pass
        // is the one that closes it.
        let (words, asked) = if soon.in_ms > 0 {
            let in_ms = human_millis(soon.in_ms as u64);
            (
                format!("`{session}` is closed by its hard bound in {in_ms}"),
                format!(
                    "`{session}` has been open {} and the reaper closes it in {in_ms}, once no \
                     turn, no job and no armed watch of its own is running. Hold it, land it, or \
                     let it close?",
                    human_millis(soon.ttl_ms.saturating_sub(soon.in_ms).max(0) as u64),
                ),
            )
        } else {
            let past = human_millis(soon.in_ms.unsigned_abs());
            (
                format!("`{session}`'s hard bound passed {past} ago and it stayed open"),
                format!(
                    "`{session}`'s hard bound of {} passed {past} ago; something was running, so \
                     the reaper left it. It goes at the first idle pass after that. Hold it, or is \
                     its work done?",
                    human_millis(soon.ttl_ms as u64),
                ),
            )
        };
        self.board.upsert_model(&[(
            words.clone(),
            TodoStatus::Pending,
            vec![TodoNeed::Operator {
                question: asked,
                options: vec![
                    format!("Keep it: `letibot hold {session}`"),
                    "Done: close it".to_string(),
                    "Leave it: the reaper decides".to_string(),
                ],
            }],
        )]);
        let _ = self.persisted(json!({ "row": words }));
        self.say(&format!(
            "{session} is at its hard bound - a package is closed {} after it was opened or \
             reopened unless it is working - and a row on your board asks whether it is wanted",
            human_millis(soon.ttl_ms as u64)
        ));
    }

    /// One note on this seat's channel, or to a waiting `todo-wait`.
    pub fn say(&self, text: &str) {
        let n = self.notes.fetch_add(1, Ordering::SeqCst);
        if self.nag.note(text) {
            return;
        }
        if let Some(outbox) = self
            .outbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            outbox.record(
                format!("placement:{n}"),
                notice(&self.handle, "placement", text),
            );
        }
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// The operator's reply to a row's question, recorded on the row as the words they used. A seat
    /// has no card to offer options on, so there is nothing here to validate but the row and the
    /// question.
    pub fn answer(&self, args: &Value) -> Result<Value, String> {
        let content = arg(args, "content")?;
        let question = arg(args, "question")?;
        let reply = arg(args, "reply")?;
        self.board
            .answer_operator(&content, &question, &reply)
            .map_err(|why| format!("nothing was written: {why}"))?;
        Ok(self.persisted(json!({
            "said": format!(
                "the operator's answer is on `{}`: the row no longer waits on them.\n\n{}",
                content.trim(),
                render(&self.board.snapshot())
            ),
        })))
    }

    /// An answer the OPERATOR gave in a head, adopted from the store. The question card is the
    /// daemon's (see `crate::seat_asks`), and the store is where its answer lands - so this board
    /// reads its own row back and takes the reply the person chose, once. Each line returned is
    /// the note a waiting `todo-wait` reports, which is what wakes the session.
    pub fn adopt_answers(&self) -> Vec<String> {
        let Ok(store) = opened(&self.store) else {
            // A store that will not open is not an answer; the next pass asks again.
            return Vec::new();
        };
        let Ok(stored) = store.seat_todos(&self.id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for row in &self.board.snapshot() {
            let Some(answered) = stored
                .iter()
                .find(|s| s.content.trim() == row.content.trim())
            else {
                continue;
            };
            for need in &answered.needs {
                let TodoNeed::Answered {
                    question, reply, ..
                } = need
                else {
                    continue;
                };
                // Only a question THIS board still holds open: an answer to one it never asked,
                // or to one already settled, must not be written twice.
                let mine = row
                    .needs
                    .iter()
                    .any(|n| matches!(n, TodoNeed::Operator { question: q, .. } if q.trim() == question.trim()));
                if !mine {
                    continue;
                }
                if self
                    .board
                    .answer_operator(&row.content, question, reply)
                    .is_err()
                {
                    continue;
                }
                out.push(format!(
                    "[answer] on \"{}\": you asked \"{}\" — {}. The row no longer waits on the \
                     operator; it can start.",
                    row.content.trim(),
                    question.trim(),
                    reply.trim()
                ));
            }
        }
        out
    }

    /// Rows the operator filed onto this board from a head (`POST /v1/seats/{id}/todos`), and the
    /// state they moved one of their own rows to (`PATCH` on the same route). The board lives in
    /// this process, so a head cannot write the store under it: it drops one file per act in
    /// [`filed_dir`], and the row joins the operator's half here or has its state moved - only a
    /// row the operator wrote, since a model's row is the model's to move. One note per act adopted.
    pub fn adopt_filed(&self) -> Vec<String> {
        let dir = filed_dir(&self.store, &self.id);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for file in files {
            let row = std::fs::read(&file)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let _ = std::fs::remove_file(&file);
            let Some(content) = row
                .as_ref()
                .and_then(|v| v["content"].as_str())
                .map(str::trim)
                .filter(|c| !c.is_empty())
            else {
                continue;
            };
            // A state the operator moved from a head: on their own row, and nothing else about it.
            let moved = row
                .as_ref()
                .and_then(|v| v.get("status").cloned())
                .and_then(|s| serde_json::from_value::<TodoStatus>(s).ok());
            if let Some(status) = moved {
                if let Some(text) = self.adopt_move(content, status) {
                    out.push(text);
                }
                continue;
            }
            if self
                .board
                .snapshot()
                .iter()
                .any(|r| r.content.trim() == content)
            {
                continue;
            }
            let mut mine = self.board.operator_snapshot();
            mine.push(TodoItem {
                content: content.to_string(),
                status: TodoStatus::Pending,
                by: letibot_tokencore::store::TodoBy::Operator,
                when: None,
                needs: Vec::new(),
                priority: None,
                raised_by: None,
            });
            self.board.set_operator(mine);
            self.persisted(json!({}));
            out.push(format!(
                "[filed] the operator put \"{content}\" on your board. Pick it up when it is next."
            ));
        }
        out
    }

    /// A state the operator moved on one of their own rows from a head: adopted onto the board
    /// here, once, with the note that says so. A row the model wrote, or one the board lacks, is
    /// left alone - the model moves its own rows, and a move for a row nobody here holds waits for
    /// nothing.
    fn adopt_move(&self, content: &str, status: TodoStatus) -> Option<String> {
        let mut mine = self.board.operator_snapshot();
        let Some(row) = mine.iter_mut().find(|r| r.content.trim() == content) else {
            return self.adopt_aside(content, status);
        };
        if row.status == status {
            return None;
        }
        row.status = status;
        self.board.set_operator(mine);
        self.persisted(json!({}));
        Some(match status {
            TodoStatus::Completed => {
                format!("[done] the operator marked \"{content}\" done on your board")
            }
            TodoStatus::InProgress => {
                format!("[in progress] the operator marked \"{content}\" in progress on your board")
            }
            TodoStatus::Postponed => format!(
                "[aside] the operator set \"{content}\" aside on your board; nothing is reminded of \
                 it until they lift it"
            ),
            TodoStatus::Cancelled => format!(
                "[struck off] the operator struck \"{content}\" off your board; it stays, marked, and \
                 you still see it"
            ),
            TodoStatus::Pending => {
                format!("[pending] the operator put \"{content}\" back in the list on your board")
            }
        })
    }

    /// The operator set a model's row aside from a head, or put one back: `set_states`, the TUI's
    /// `/todo postpone` door. Any other state on a model's row is the model's and is left alone.
    fn adopt_aside(&self, content: &str, status: TodoStatus) -> Option<String> {
        let row = self
            .board
            .model_snapshot()
            .into_iter()
            .find(|r| r.content.trim() == content)?;
        let allowed = match status {
            TodoStatus::Postponed => !matches!(
                row.status,
                TodoStatus::Completed | TodoStatus::Cancelled | TodoStatus::Postponed
            ),
            TodoStatus::Pending => row.status == TodoStatus::Postponed,
            _ => false,
        };
        if !allowed {
            return None;
        }
        self.board
            .set_states(&[(row.content.clone(), status)])
            .ok()
            .filter(|n| *n > 0)?;
        self.persisted(json!({}));
        Some(match status {
            TodoStatus::Postponed => format!(
                "[aside] the operator set your row \"{content}\" aside; nothing is reminded of it \
                 until they put it back"
            ),
            _ => format!("[pending] the operator put your row \"{content}\" back in the list"),
        })
    }

    /// What a write leaves behind: the board on disk, the clock re-armed, and the tool's own reply.
    fn settled(&self, invocation: Invocation) -> Result<Value, String> {
        use letibot_transcript::ToolOutcome;
        // A refusal is the tool's, and BOTH halves travel: the reason names the argument that is
        // wrong, the payload says what nothing-was-written means. The MCP layer turns this into
        // `isError`, which is what a failed tool call is.
        let refusal = match &invocation.outcome {
            ToolOutcome::Failed { reason } => Some(reason.clone()),
            ToolOutcome::NotRun { why } => Some(why.clone()),
            _ => None,
        };
        if let Some(refusal) = refusal {
            return Err(format!("{refusal}\n\n{}", invocation.payload));
        }
        Ok(self.persisted(json!({ "said": invocation.payload })))
    }

    /// The answer to a call that changed the board: what it said and whether the store took them -
    /// a board that could not be written is said out loud rather than silently living in one
    /// process's memory. The rows are NOT here: the write's reply names the rows the call
    /// changed, and `todos` is where the board is read.
    fn persisted(&self, mut answer: Value) -> Value {
        let stored = opened(&self.store)
            .and_then(|s| {
                s.put_seat_todos(&self.id, &self.board.snapshot())
                    .map_err(|e| e.to_string())
            })
            .err();
        answer["version"] = json!(self.board.version());
        answer["stored"] = json!(stored.is_none());
        if let Some(why) = stored {
            answer["store_error"] = json!(format!(
                "the board is in this process only until the store can be written: {why}"
            ));
        }
        self.touch();
        answer
    }

    /// The packages and their open jobs, the seat's OWN jobs, and the processes its rows wait on -
    /// as the plan check reads them, with a signature of the reading: a pass that finds the same
    /// signature does not re-arm and cannot postpone the check.
    fn packages(&self, rows: &[TodoItem]) -> (ChildSessions, RunningJobs, String) {
        let states: Vec<State> = self
            .heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|head| head.snapshot())
            .collect();
        // Before anything is read from them: a package's silence clock is its TURN, and this is the
        // one place that sees every held head once a pass. A session this bridge did not open has no
        // entry in the ledger, and nothing is stamped for it.
        for state in &states {
            if matches!(state.turn, Turn::Running) {
                self.package_age.turned(&state.session);
            }
        }
        let now = Instant::now();
        let (children, mut jobs, from_heads) = {
            let mut working = self.working.lock().unwrap_or_else(|e| e.into_inner());
            read_packages(&states, &mut working, now)
        };
        let mut signature = format!("v{}", self.board.version());
        signature.push_str(&from_heads);
        // The seat's own jobs: no daemon runs them, so the check names them as this board's own -
        // and a row waiting on one is quiet until the reaper says it ended.
        for job in self.jobs.open() {
            signature.push_str(&format!("|seat:{}", job.handle));
            jobs = jobs
                .running(job.handle.clone())
                .about(job.handle.clone(), job.command.clone());
        }
        for job in self.session_jobs() {
            if job.state == "running" {
                signature.push_str(&format!("|session:{}", job.handle));
                jobs = jobs
                    .running(job.handle.clone())
                    .about(job.handle, job.command);
            }
        }
        // And its own background tasks, which only the seat can see end: running from the call that
        // attached a wait on one to the call that reports it done, and in the signature for the same
        // reason a job is - their leaving it is what makes the row askable again.
        for id in self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open_ids()
            .map(str::to_string)
            .collect::<Vec<_>>()
        {
            signature.push_str(&format!("|task:{id}"));
            jobs = jobs
                .running(id.as_str())
                .about(id, "one of this seat's own background tasks");
        }
        // And the processes the board names by pid: the only fact about them is the process table,
        // so it is read here and the pair travels to the narrowing - and into the signature, because
        // an exit is what makes the row askable again.
        for ((pid, start), up) in pid_readings(rows) {
            signature.push_str(&format!("|pid:{pid}:{up}"));
            if up {
                jobs = jobs.pid(pid, start);
            }
        }
        (children, jobs, signature)
    }

    /// The open jobs of every package and of the seat itself, as the board's `job` waits are
    /// resolved against, beside the seat's own background tasks - open, or the ones it reported done
    /// so that a wait on one is refused as over rather than unknown.
    fn open_jobs(&self) -> PackageJobs {
        let heads: Vec<Arc<Head>> = self
            .heads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        let mut open: Vec<String> = Vec::new();
        for head in heads {
            open.extend(head.snapshot().jobs_open);
        }
        open.extend(self.jobs.open().into_iter().map(|j| j.handle));
        open.extend(
            self.session_jobs()
                .into_iter()
                .filter(|j| j.state == "running")
                .map(|j| j.handle),
        );
        open.sort();
        open.dedup();
        PackageJobs {
            open,
            tasks: self.tasks.clone(),
        }
    }

    /// Push this seat's nags - and its own jobs' endings - on `tx` from now on, watching the board
    /// and the packages while the bridge lives. Called once, when the client has initialized and a
    /// channel frame is legal; a second call only re-points the channel at the new client.
    pub fn watch(seat: &Arc<Seat>, tx: Sender<Value>) {
        let mut outbox = seat.outbox.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(outbox) = outbox.as_ref() {
            outbox.attach(tx);
            return;
        }
        let made = Outbox::at(crate::daemon::rundir().join(format!(
            "{}.seat-nag-{}",
            crate::seat_nag::dir_key(&seat.store),
            seat.handle.replace(['/', '@', ':'], "-")
        )));
        made.attach(tx);
        seat.jobs.attach(made.clone());
        *outbox = Some(made.clone());
        drop(outbox);
        let seat = seat.clone();
        let _ = std::thread::Builder::new()
            .name("leticode-seat-todo".into())
            .spawn(move || run(&seat, &made));
    }
}

/// The watcher: the session's schedule over the seat's own idleness. It re-arms when the board or a
/// package moves or the seat has called a tool, and asks the clock on every pass; `due_now` disarms
/// before the push, so a slow delivery does not fire twice.
fn run(seat: &Arc<Seat>, outbox: &Arc<Outbox>) {
    let mut armed_for = String::new();
    // Another board is read on a slow tick, not on every pass: a pass is 250 ms, and the note a
    // freed wait earns is news within the second rather than at it.
    let mut swept = Instant::now();
    loop {
        let now = Instant::now();
        // Before the reading below, so a row the sweep just freed is askable on this same pass and
        // the note and the nag travel together.
        if now.saturating_duration_since(swept) >= SWEEP {
            swept = now;
            // An answer the operator gave in a head lands in the STORE, because the card is the
            // daemon's (see `letibot_harnessd::seat_asks`): it is adopted here, on the same slow
            // tick, and the note is what wakes a waiting `todo-wait`.
            for text in seat.adopt_filed() {
                let n = seat.notes.fetch_add(1, Ordering::SeqCst);
                if !seat.nag.note(&text) {
                    outbox.record(format!("filed:{n}"), nag(seat.handle(), &text));
                }
                seat.dirty.store(true, Ordering::SeqCst);
            }
            for text in seat.adopt_answers() {
                let n = seat.notes.fetch_add(1, Ordering::SeqCst);
                if !seat.nag.note(&text) {
                    outbox.record(format!("answer:{n}"), nag(seat.handle(), &text));
                }
                seat.dirty.store(true, Ordering::SeqCst);
            }
            if let Some(text) = seat.free_waits() {
                let n = seat.notes.fetch_add(1, Ordering::SeqCst);
                outbox.record(format!("wait:{n}"), nag(seat.handle(), &text));
                seat.dirty.store(true, Ordering::SeqCst);
            }
            // A package of this seat's that has neither turned nor pushed for its alert's threshold.
            // The head's LEASE cannot be the clock for this: an attached head renews it on every
            // reaper pass (`renew_held`), so a parked package never looks idle there. The turn the
            // seat has watched, and the branch's own ref, are the two facts that can run out.
            // One alert per episode, which `take_stalls` is what enforces.
            for (session, stall) in seat.package_age.take_stalls() {
                seat.package_stalled(&session, &stall);
            }
            // And a package nearing the bound the reaper closes an idle owner at. The reaper acts;
            // this is the word said an hour first, so a package that was never meant to end is held
            // or promoted rather than found closed. One alert per due instant, and an owner row is
            // the only place the bound and the exemption live.
            seat.warn_closing_soon();
        }
        let rows = seat.board.snapshot();
        let (children, jobs, signature) = seat.packages(&rows);
        let dirty = seat.dirty.swap(false, Ordering::SeqCst);
        let active = *seat.active.lock().unwrap_or_else(|e| e.into_inner());
        let mut clock = seat.clock.lock().unwrap_or_else(|e| e.into_inner());
        let moved = dirty || signature != armed_for;
        armed_for = signature;
        if let Some(notice) = a_pass_holding(
            &mut clock,
            &rows,
            &children,
            &jobs,
            moved,
            active,
            now,
            // A `todo_write` of this seat's that is mid-flight has written its rows and not yet
            // attached the wait it carries, and a check reading the board in that gap names the row a
            // moment before the wait registers. The deadline is not spent, so the next pass asks again.
            seat.board.write_in_flight(),
        ) && let Some(text) = notice
        {
            // ONE delivery, decided here: the waiter that holds this seat carries the nag and the
            // channel is silent, or - with nobody waiting - the frame goes as it always did. A
            // client started without the channels flag drops a frame silently, which is the loss a
            // monitor of the same notice replaces.
            if !seat.nag.note(&text) {
                // A new key per delivery: a plan said again on the ladder is news, and the
                // outbox's key is what would otherwise silence its own repeat.
                let n = seat.notes.fetch_add(1, Ordering::SeqCst);
                outbox.record(format!("nag:{n}"), nag(seat.handle(), &text));
            }
        }
        drop(clock);
        std::thread::sleep(PASS);
    }
}

/// The packages and their open jobs out of the heads' snapshots, split from [`Seat::packages`] so a
/// test states a reading as a value. A package is a child until it ends - see [`still_a_child`]. One
/// whose head could not be read says `cannot say`, never that it ended. A daemon from an older build
/// is read like this one - every frame it sends is read - with the skew as a note beside the reading
/// (`RunningChild::older_daemon`), never as the reading's gap.
fn read_packages(
    states: &[State],
    working: &mut HashMap<String, Working>,
    now: Instant,
) -> (ChildSessions, RunningJobs, String) {
    let mut children = ChildSessions::none();
    let mut jobs = RunningJobs::none();
    let mut at_work: HashSet<String> = HashSet::new();
    let mut signature = String::new();
    for state in states {
        let running = matches!(state.turn, Turn::Running);
        let unknown = state.unreadable_word();
        // The skew a deploy leaves, as the note it is. Half of the signature too: it leaves the
        // board's sentence when the session restarts onto the new build, and that is a change in
        // the plan's reading like any other.
        let older_daemon = state.older_daemon();
        // The child verdict is part of the reading, so it is half the signature too: closing out
        // its last own row is the moment this package's wait is met, and a pass blind to that would
        // sit out the one change it exists to notice.
        let held = still_a_child(state);
        // The trust flag is half the signature: a head that starts or stops being readable is a
        // change in the plan's reading, so the check must re-arm on it. So is the job list's arrival:
        // the moment the head can answer for its jobs is the moment a row waiting on one may be asked
        // about again.
        signature.push_str(&format!(
            "|{}:{running}:{}:{:?}:{older_daemon:?}:{}:{held}",
            state.session,
            state.is_readable(),
            state.jobs_open,
            state.jobs_seen,
        ));
        for handle in &state.jobs_open {
            jobs = jobs
                .running(handle.clone())
                // A package's job is the PACKAGE's: the check names it as such and offers the
                // package's turn instead (`docs/seat-todo.md`).
                .of_package(handle.clone(), state.session.clone());
        }
        // A job list this head has not fetched yet is as good as a skipped frame: a handle the reading
        // does not hold may well be running, and a row waiting on one read against that empty list is
        // a row asked to start on a lie. This is the reconnect: the head re-attaches, asks, and until
        // the answer lands its list is empty because it has not looked.
        let blind_about_jobs = unknown.is_some() || !state.jobs_seen;
        if blind_about_jobs {
            jobs = jobs.uncertain();
        }
        if !blind_about_jobs && !held {
            continue;
        }
        at_work.insert(state.session.clone());
        let entry = working.entry(state.session.clone()).or_insert(Working {
            since: now,
            last_seq: state.seq,
            last_change: now,
        });
        // A job of its own running is the package's evidence of work, as a new event is.
        if state.seq != entry.last_seq || !state.jobs_open.is_empty() {
            entry.last_seq = state.seq;
            entry.last_change = now;
        }
        children = children.running(
            state.session.clone(),
            RunningChild {
                age: now.saturating_duration_since(entry.since),
                // An unreadable head's silence is this bridge's blindness, not the package's: the
                // gap would be a fact about the reading and not about the work.
                quiet_for: unknown
                    .is_none()
                    .then(|| now.saturating_duration_since(entry.last_change)),
                working: running || !state.jobs_open.is_empty(),
                unknown,
                older_daemon,
            },
        );
    }
    working.retain(|id, _| at_work.contains(id));
    (children, jobs, signature)
}

/// The processes the board waits on, by pid and start time - the pair an edge on a process
/// carries, read off the table. Deduplicated, because two rows may wait on one gate.
fn pid_waits(rows: &[TodoItem]) -> Vec<(u32, u64)> {
    let mut out: Vec<(u32, u64)> = rows
        .iter()
        .flat_map(|r| r.needs.iter())
        .filter_map(|n| match n {
            TodoNeed::Pid { pid, start } => Some((*pid, *start)),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The pid edges the board waits on and whether each is still up, deduplicated. An edge with no
/// start time is matched on its pid alone, or every such wait would read as already ended.
fn pid_readings(rows: &[TodoItem]) -> Vec<((u32, u64), bool)> {
    pid_waits(rows)
        .into_iter()
        .map(|(pid, start)| ((pid, start), procs::alive_edge(pid, start)))
        .collect()
}

/// One pass of the watcher, as a value: `None` when the check is not due, else what it said - the
/// notice, or `None` for a delivery with nothing left to ask about. Split out of [`run`] so a test
/// can drive twenty passes over one plan without a daemon to hold the packages. The tests' shape: a
/// seat's real pass goes through [`a_pass_holding`] with its own board state, so this one is built
/// only for tests and is said so (`a_pass` is dead code in a lib build, which clippy reads as a bug).
#[cfg(test)]
fn a_pass(
    clock: &mut TodoNagClock,
    rows: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
    moved: bool,
    active: Instant,
    now: Instant,
) -> Option<Option<String>> {
    a_pass_holding(clock, rows, children, jobs, moved, active, now, false)
}

/// [`a_pass`] with the board's mid-write state, which only `Seat::run` can read for itself: while a
/// `todo_write` call is in flight its rows are on the board and the wait it attaches is not (an
/// `ask`'s edge lands after the room has taken the question), so a check that fires in that gap names
/// a row a moment before the wait it is in progress for registers. Held, the deadline is not
/// spent - the pass is simply not taken, and the next one asks the same question.
#[allow(clippy::too_many_arguments)] // one argument per thing a pass reads, and `a_pass`'s shape is the tests'
fn a_pass_holding(
    clock: &mut TodoNagClock,
    rows: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
    moved: bool,
    active: Instant,
    now: Instant,
    board_mid_write: bool,
) -> Option<Option<String>> {
    if board_mid_write {
        return None;
    }
    if moved {
        // `rearm_from` and not `rearm`: a seat that is still calling tools is working, so the
        // deadline moves with its last call - a session's, by contrast, must not be postponed
        // by a monitor waking it.
        clock.rearm_from(rows, active, children, jobs);
    }
    if !clock.due_now(now) {
        return None;
    }
    let askable = the_plan_as_checked(rows, children, jobs);
    let notice = unfinished_plan(&askable, rows, children, jobs);
    // A seat is nagged once per change of its PLAN, and this is that rule. The clock is armed at the
    // re-ask instant of every wait on the board while the plan key holds no ages, so one plan that
    // had not moved came back nine times in nine minutes over a board of outside waits. A pass that
    // found the plan the seat has read says nothing, and is NOT recorded: the ladder doubles per
    // delivery, so its next step stays where the last thing the seat was told put it.
    if clock.said_this_plan_already(&askable, now) {
        return Some(None);
    }
    // Recorded before the push, for `TodoNagClock::said`'s reason: a notice whose write failed
    // still counts as said, or it would come back at every pass. Recorded by the PLAN, so that the
    // packages' jobs coming and going are not twenty reasons to ask one plan again.
    clock.said_plan(&askable, notice.clone(), now);
    // A check that names no act wakes nobody, and the seat's model spends a whole prompt reading it:
    // the PARKED line waits on the person's answer, and the WAITING re-ask asks whether a wait that
    // reports its own ending has ended. The daemon's door reads the same predicate, so the two
    // doors cannot disagree about who is left alone. Recorded above, so it is not asked again either.
    if notice.as_deref().is_some_and(check_names_no_act) {
        return Some(None);
    }
    Some(notice)
}

/// The channel notification for one notice: the same frame a held session's events use, so a client
/// reads one kind of event and `meta.event` says which.
pub fn nag(seat: &str, text: &str) -> Value {
    notice(seat, "todo", text)
}

/// One channel notification under any event word: what a notice beside the plan check is (a room
/// channel that is off for good, say), so the session hears it where the operator reads.
pub fn notice(seat: &str, event: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "notifications/claude/channel",
        "params": {
            "content": text,
            "meta": { "source": "seat", "event": event, "seat": seat },
        },
    })
}

/// The other boards a `todo` wait may name, as this seat reads them: the daemon's store, opened
/// read-only per call, and the words this seat's own handle is built from. A seat has no daemon of
/// its own, so a read of the store is the whole of what it can see of another board.
struct SeatBoards {
    path: PathBuf,
    folder: Option<PathBuf>,
    words: Vec<String>,
}

impl Boards for SeatBoards {
    fn board_of(&self, seat: &str) -> Result<Board, String> {
        if !crate::store::exists(&self.path) {
            return Err(crate::known_issue::append(
                "no_store",
                format!(
                    "there is no store at {} yet - it is the daemon's file, so `leticode_start` is \
                     what opens one",
                    self.path.display()
                ),
            ));
        }
        // `todo` is kept per project, so the folder names the file a session's board is in; a seat
        // with no folder still reads another SEAT's board, which is in the shared file.
        let table = match self.folder.is_some() {
            true => "todo",
            false => "seat_todo",
        };
        let store = crate::store::open_read(&self.path, table, self.folder.as_deref())?;
        board_of(&store, &self.words, seat)
    }
}

/// The seat's packages as the tool's child resolver: the sessions this bridge holds. A seat writes
/// its own board and no other, so a `target` write is refused rather than aimed at a package.
struct Packages {
    heads: Arc<Mutex<HashMap<String, Arc<Head>>>>,
}

impl ChildTodos for Packages {
    fn upsert_child(
        &self,
        target: &str,
        _rows: &[(String, TodoStatus, Vec<TodoNeed>)],
    ) -> Result<Vec<TodoItem>, String> {
        Err(format!(
            "`{target}` is a package of this seat, and a seat writes its own board: a package's rows \
             belong to the package's session, which has its own `todo_write`. Send the row on your \
             own board and mark it waiting on `{target}` with `wait_on`"
        ))
    }

    fn own_child(&self, asked: &str) -> Result<String, String> {
        let heads = self.heads.lock().unwrap_or_else(|e| e.into_inner());
        if heads.contains_key(asked) {
            return Ok(asked.to_string());
        }
        let mut held: Vec<&str> = heads.keys().map(String::as_str).collect();
        held.sort();
        Err(if held.is_empty() {
            format!("`{asked}` is not a package of this seat: this bridge holds no session")
        } else {
            format!(
                "`{asked}` is not a package of this seat. It holds {}: a wait on a session this \
                 bridge does not hold would never end here",
                held.iter()
                    .map(|h| format!("`{h}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }
}

/// The open jobs of the seat's packages, as `TodoWriteTool`'s job table, beside the seat's own
/// background tasks. A handle it does not hold is kept, as a process host's table keeps one from
/// before a restart; a task the seat reported done is found here as ended, so a wait on it refuses.
#[derive(Default)]
pub struct PackageJobs {
    open: Vec<String>,
    tasks: Arc<Mutex<SeatTasks>>,
}

impl PackageJobs {
    fn is_open(&self, asked: &str) -> bool {
        self.open.iter().any(|h| h == asked)
    }

    fn tasks(&self) -> std::sync::MutexGuard<'_, SeatTasks> {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl JobTable for PackageJobs {
    fn look(&self, asked: &str) -> Result<Found, JobLookup> {
        // Only a package's OPEN jobs are here, so a handle it holds is a job still running: the
        // bridge has no name for a job, and no table of the ones a daemon has settled.
        if self.is_open(asked) {
            return Ok(Found {
                handle: asked.to_string(),
                running: true,
                word: "running".into(),
            });
        }
        self.tasks().found(asked).ok_or(JobLookup::Unknown)
    }

    fn knows(&self, name: &str) -> bool {
        self.is_open(name) || self.tasks().knows(name)
    }

    fn unknown(&self, asked: &str) -> Invocation {
        let have = if self.open.is_empty() {
            "no package of this seat has a job running".to_string()
        } else {
            format!(
                "the open jobs are {}",
                self.open
                    .iter()
                    .map(|h| format!("`{h}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        Invocation::failed(
            format!("no job called `{asked}`"),
            format!(
                "{have}. This table takes a package's job by the handle `leticode_status` lists \
                 in its `jobs_open` - the `j…` the daemon minted - or a task of the seat's own \
                 tool by its id: {TASK_ID_SHAPE}. Nothing else is a wait this seat could end."
            ),
        )
    }

    fn several(&self, asked: &str) -> Invocation {
        // A handle names one job by construction, so this is the unknown case under another word.
        self.unknown(asked)
    }

    fn seat_tasks(&self) -> Option<&Mutex<SeatTasks>> {
        Some(self.tasks.as_ref())
    }
}

/// A string argument, or a refusal naming the field.
fn arg(args: &Value, key: &str) -> Result<String, String> {
    match args.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
        Some(Value::String(_)) => Err(format!("`{key}` is empty")),
        Some(_) => Err(format!("`{key}` must be a string")),
        None => Err(format!("`{key}` is required")),
    }
}

/// Move a board this seat left under its handle to the id it writes under now, at connect. Silent on
/// every way it can fail: a store with no file, a key with nothing under it, or an id that already
/// has a board of its own is not an error - the board it reads next is still this seat's.
fn moved(store: &std::path::Path, from: &str, to: &str) {
    if from == to || !crate::store::exists(store) {
        return;
    }
    if let Ok(s) = crate::store::open(store, "seat_todo", None) {
        let _ = s.move_seat_board(from, to);
    }
}

/// The board on disk, or nothing. A store that does not exist is not created here: it is the
/// daemon's file, and a bridge that made one would be a second writer in a folder with no daemon.
fn load(store: &std::path::Path, seat: &str) -> Vec<TodoItem> {
    if !crate::store::exists(store) {
        return Vec::new();
    }
    crate::store::open(store, "seat_todo", None)
        .ok()
        .and_then(|s| s.seat_todos(seat).ok())
        .unwrap_or_default()
}

/// The store the board is kept in, or the sentence a caller needs: a bridge started before any
/// daemon has no file yet, and `leticode_start` is what makes one.
/// Where a head drops the rows it files onto seat `id`'s board: beside the store, one folder per
/// seat, one file per row, so a write is a rename and never half a line.
pub fn filed_dir(store: &std::path::Path, id: &str) -> PathBuf {
    let base = if store.is_dir() {
        store
    } else {
        store.parent().unwrap_or(store)
    };
    base.join("seat-filed")
        .join(id.replace(['/', '@', ':', '.'], "-"))
}

/// File one row for seat `id`: written to a temporary name, then renamed into the folder.
pub fn file_row(store: &std::path::Path, id: &str, content: &str) -> Result<(), String> {
    file_act(store, id, json!({ "content": content }))
}

/// File one state the operator moved on a row of seat `id`'s board - the same folder and the same
/// one-file-one-act rule as a filed row, so the bridge's sweep adopts both and a head never writes
/// the store under the board.
pub fn file_move(
    store: &std::path::Path,
    id: &str,
    content: &str,
    status: TodoStatus,
) -> Result<(), String> {
    file_act(store, id, json!({ "content": content, "status": status }))
}

fn file_act(store: &std::path::Path, id: &str, act: Value) -> Result<(), String> {
    let dir = filed_dir(store, id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = format!("{stamp:032}-{}", std::process::id());
    let tmp = dir.join(format!("{name}.tmp"));
    let body = act.to_string();
    std::fs::write(&tmp, body)
        .and_then(|()| std::fs::rename(&tmp, dir.join(format!("{name}.json"))))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

fn opened(store: &std::path::Path) -> Result<Store, String> {
    if !crate::store::exists(store) {
        return Err(format!(
            "there is no store at {} yet: it is the daemon's file, so `leticode_start` is what \
             opens one",
            store.display()
        ));
    }
    crate::store::open(store, "seat_todo", None)
}

/// The board as one sentence per row, for an answer that changed nothing but an edge: the shape the
/// tool's own reply uses, so a reader of either sees the same list.
fn render(rows: &[TodoItem]) -> String {
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        // The wire's own words, so a row reads the same here as it does in the store.
        let word = match row.status {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in progress",
            TodoStatus::Completed => "completed",
            TodoStatus::Postponed => "postponed",
            TodoStatus::Cancelled => "cancelled",
        };
        out.push_str(&format!("{}. [{word}] {}\n", i + 1, row.content));
    }
    out
}

/// A package is still the seat's child - its `child` wait holds - while its turn runs, it waits on
/// a job of its own, holds an ask, or the DAEMON says it waits on anything; and, once its turn has
/// ended, until it has closed out its own plan. A plain turn end is not an ending: a package ends
/// many turns while its work runs - a turn ends to wait for a room reply, for a check on another
/// box, for the next wake - and each of those endings used to free the seat's row and re-ask it.
/// Its own board is the package's word on whether it is finished: a row it left open is work it has
/// said is not over.
fn still_a_child(state: &State) -> bool {
    // Gone in a way nothing follows, whatever its board holds: this bridge stopped the session
    // (`leticode_stop`), its daemon closed the connection, its boot can never run, or its turn ended
    // in a failure. The open rows of a stopped package are a plan nobody is going to finish.
    if state.stopped
        || state.closed.is_some()
        || state.boot_failed.is_some()
        || matches!(state.turn, Turn::Failed(_))
    {
        return false;
    }
    matches!(state.turn, Turn::Running)
        || !state.jobs_open.is_empty()
        || !state.asks.is_empty()
        // `waiting_on` is the job watcher's answer and `jobs_open` the process host's, and a job
        // whose completion is queued is at work and not running.
        || !state.activity.waiting_on().is_empty()
        // A head that has never seen a turn is a package that is STARTING: a wait attached between
        // `leticode_start` and the first turn must not read as one that has ended.
        || !state.turned
        // Between turns. Only an open row holds the wait: `postponed` and `cancelled` are the
        // operator setting work aside, and a struck-off row is nobody's to finish.
        || state.todos.iter().any(|row| {
            matches!(
                row.status,
                letibot_sessionlog::event::TodoStatus::Pending
                    | letibot_sessionlog::event::TodoStatus::InProgress
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use letibot_sessionlog::activity::{Activity, Waiting};
    use letibot_tokencore::store::TodoBy;
    use letibot_tools::builtins::todo::{ChildDoing, child_doing, has_room_to_breathe};

    /// A row with no waits, as a seat writes one.
    fn row(content: &str, status: TodoStatus) -> TodoItem {
        TodoItem {
            content: content.into(),
            status,
            by: TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        }
    }

    /// A card the package is stopped on, as its head folds one - enough of one for the seat's
    /// question, which is only whether the package is holding an ask.
    fn an_ask() -> crate::head::Ask {
        crate::head::Ask {
            req_id: "adj-s-pkg-0001".into(),
            kind: "permission".into(),
            call_id: Some("call_1".into()),
            tool: "bash".into(),
            summary: "run the check on the build box".into(),
            target: "ssh dead@192.168.1.145".into(),
            access: String::new(),
            options: vec![crate::head::AskOption {
                option_id: "0".into(),
                label: "allow once".into(),
                kind: "allow".into(),
            }],
            options_note: String::new(),
            choices: Vec::new(),
            deadline: None,
            from: None,
        }
    }

    #[test]
    fn the_newest_in_progress_row_is_the_one_a_seat_reports() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-seat-newest-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("sessions.db");
        Store::open(&path)
            .expect("the store")
            .put_seat_todos(
                "lab/cc-1",
                &[
                    row("the old row", TodoStatus::InProgress),
                    row("the new row", TodoStatus::InProgress),
                ],
            )
            .expect("the board");
        let heads = Arc::new(Mutex::new(HashMap::new()));
        let seat = Seat::new("cc@x", "lab/cc-1", path.clone(), heads);
        assert_eq!(seat.in_progress_row(), "the new row");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `todo_write` call in flight has written its rows and not yet attached the wait it
    /// carries - an `ask`'s edge goes in only after the room has taken the question. A pass landing in
    /// that gap names the row a moment before the wait registers, so the seat holds the board for the
    /// whole call and the pass is not taken at all.
    #[test]
    fn a_pass_is_not_taken_while_a_write_of_the_board_is_in_flight() {
        // One open row with no wait: the check has something to say about it, which is what makes
        // this fixture able to fail.
        let rows = vec![row("hand the lab1 hosts over", TodoStatus::InProgress)];
        let none = ChildSessions::none();
        let no_jobs = RunningJobs::none();
        let now = Instant::now();
        let later = now + Duration::from_secs(90);

        let mut clock = TodoNagClock::with_window(Duration::from_secs(60));
        clock.rearm(&rows, now, &none, &no_jobs);
        let said = a_pass_holding(&mut clock, &rows, &none, &no_jobs, false, now, later, false);
        assert!(
            matches!(said, Some(Some(_))),
            "the deadline has passed and the row is askable, so the pass speaks: {said:?}"
        );

        // The same pass, with the board held: no notice, and the deadline is not spent on it.
        let mut held = TodoNagClock::with_window(Duration::from_secs(60));
        held.rearm(&rows, now, &none, &no_jobs);
        assert_eq!(
            a_pass_holding(&mut held, &rows, &none, &no_jobs, false, now, later, true),
            None,
            "a check that fires mid-call names a row a moment before its wait lands"
        );
        assert!(
            held.due_at().is_some_and(|d| d <= later),
            "and the deadline is still there for the pass after the call"
        );

        // The hold itself: a guard the tool takes for one call, spent by `Drop` however it returns.
        let board = TodoBoard::new(vec![]);
        assert!(!board.write_in_flight(), "an idle board is readable");
        let guard = board.hold_write();
        assert!(board.write_in_flight(), "a call holds it");
        drop(guard);
        assert!(
            !board.write_in_flight(),
            "and the call's end lets the check back"
        );
    }

    /// A row waiting on a package that sits between turns on its own job stays quiet: the package
    /// has not finished, and the row is not "in progress and waits on nothing".
    #[test]
    fn a_package_waiting_on_its_own_job_between_turns_is_still_a_child() {
        // Between turns, with nothing on its own board: the package's answer, and the wait met.
        let idle = || {
            let mut state = State::of("K2");
            state.turned = true;
            state
        };
        let mut on_a_job = idle();
        on_a_job.jobs_open.insert("j84628".to_string());
        assert!(still_a_child(&on_a_job), "idle on a job of its own");
        let mut on_an_ask = idle();
        on_an_ask.asks.push(an_ask());
        assert!(still_a_child(&on_an_ask), "idle on an ask");
        let mut on_the_workers_word = idle();
        on_the_workers_word.activity = Activity::of(vec![Waiting::Job("j84628".into())]);
        assert!(
            still_a_child(&on_the_workers_word),
            "the worker sitting on something IS the fact"
        );
        let mut mid_turn = idle();
        mid_turn.turn = Turn::Running;
        assert!(still_a_child(&mid_turn), "mid-turn");
        assert!(
            !still_a_child(&idle()),
            "idle with its plan closed out has ended"
        );

        let window = Duration::from_millis(50);
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let mut waiting = row("K2 package", TodoStatus::InProgress);
        waiting.needs = vec![TodoNeed::Child { id: "K2".into() }];
        let rows = vec![waiting];
        let between_turns = ChildSessions::none().running(
            "K2",
            RunningChild {
                age: Duration::from_secs(600),
                quiet_for: Some(Duration::from_secs(30)),
                working: false,
                unknown: None,
                older_daemon: None,
            },
        );
        let jobs = RunningJobs::none()
            .running("j84628".to_string())
            .of_package("j84628".to_string(), "K2");
        let t0 = Instant::now();
        let said = a_pass(
            &mut clock,
            &rows,
            &between_turns,
            &jobs,
            true,
            t0,
            t0 + window,
        );
        assert!(
            !matches!(&said, Some(Some(text)) if text.contains("waits on nothing")),
            "{said:?}"
        );
    }

    /// One row on a package's OWN board, as its head folds it: open while the package works,
    /// completed when it has closed that row out.
    fn its_own_row(open: bool) -> letibot_sessionlog::event::TodoEntry {
        letibot_sessionlog::event::TodoEntry {
            content: "read the check result".into(),
            status: if open {
                letibot_sessionlog::event::TodoStatus::InProgress
            } else {
                letibot_sessionlog::event::TodoStatus::Completed
            },
            by: letibot_sessionlog::event::TodoBy::Model,
            when: None,
            needs: Vec::new(),
            priority: None,
            raised_by: None,
        }
    }

    /// A package between turns with rows still open on its own board has not finished, so it is
    /// still the seat's child and the row waiting on it keeps its wait. Its turn ends many times
    /// while its work runs — a turn ends to wait for a room reply, a check on another box, the next
    /// wake — and each of those endings re-asked the seat about the same row.
    #[test]
    fn a_package_between_turns_with_its_own_plan_open_is_still_a_child() {
        let between_turns = |open: bool| {
            let mut state = State::of("K2");
            state.turned = true;
            state.todos = vec![its_own_row(open)];
            state
        };
        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut working = HashMap::new();
        let (children, jobs, _) = read_packages(&[between_turns(true)], &mut working, t0);
        assert!(
            children.child("K2").is_some(),
            "a turn end with its plan open is not the ending: {children:?}"
        );

        // The seat's pass over that reading: the row is blocked, not work that can start.
        let mut waiting = row("K2 package", TodoStatus::InProgress);
        waiting.needs = vec![TodoNeed::Child { id: "K2".into() }];
        let rows = vec![waiting];
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            !matches!(&said, Some(Some(text)) if text.contains("waits on nothing")),
            "{said:?}"
        );

        // The same package with its plan closed out IS the ending: that is how a finished package
        // releases the row, and it is the only reading that does.
        let (done, _, _) = read_packages(&[between_turns(false)], &mut working, t0);
        assert!(
            done.child("K2").is_none(),
            "a turn end with nothing left on its own board is the package's answer"
        );
    }

    /// A package ends its turn many times while its work runs, and none of those endings is its
    /// ending: four of them over one open row say nothing to the seat, and each one still moves
    /// the reading, so a check blind to the difference would have spoken. The reading that speaks
    /// is the package closing out its own last row.
    #[test]
    fn a_packages_turn_ends_ask_the_seat_only_at_the_ending() {
        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut waiting = row("land the check K2 is running", TodoStatus::InProgress);
        waiting.needs = vec![TodoNeed::Child { id: "K2".into() }];
        let rows = vec![waiting];
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let mut working = HashMap::new();
        let mut armed_for = String::new();
        // A turn runs, ends with its own row still open, and the package is woken again: the shape
        // of a package waiting on a check on another box, a room reply, its next wake.
        for pass in 0..8u64 {
            let mut state = State::of("K2");
            state.turned = true;
            state.turn = if pass % 2 == 0 {
                Turn::Running
            } else {
                Turn::Idle
            };
            state.todos = vec![its_own_row(true)];
            state.seq = pass;
            let now = t0 + window * (pass as u32 + 1);
            let (children, jobs, signature) = read_packages(&[state], &mut working, now);
            let moved = signature != armed_for;
            assert!(
                moved,
                "a turn end the reading cannot see is no proof: {signature}"
            );
            armed_for = signature;
            let said = a_pass(&mut clock, &rows, &children, &jobs, moved, t0, now);
            assert!(
                !matches!(&said, Some(Some(_))),
                "pass {pass}: a turn end re-asked the seat about its row: {said:?}"
            );
            assert!(
                children.child("K2").is_some(),
                "pass {pass}: a turn end with its plan open ended the child: {children:?}"
            );
        }

        // And the ending is heard: the row's wait is met there, so the same clock and the same
        // board ask about it. Without this the drive above would pass by never asking at all.
        let mut done = State::of("K2");
        done.turned = true;
        done.todos = vec![its_own_row(false)];
        done.seq = 8;
        let now = t0 + 9 * window;
        let (children, jobs, signature) = read_packages(&[done], &mut working, now);
        assert!(
            children.child("K2").is_none(),
            "a package that closed its own plan out is finished: {children:?}"
        );
        let said = a_pass(
            &mut clock,
            &rows,
            &children,
            &jobs,
            signature != armed_for,
            t0,
            now,
        );
        assert!(
            matches!(&said, Some(Some(text)) if text.contains("waits on nothing")),
            "the ending did not release the row: {said:?}"
        );
    }

    /// What ends the wait whatever the package's board says: this bridge stopped the session, its
    /// daemon closed the connection, its boot failed, or its turn ended in a failure. A reading with
    /// nothing coming from it is an ending; a quiet one is not.
    #[test]
    fn a_stopped_closed_or_failed_package_ends_the_wait_with_its_plan_open() {
        let ends_it = |state: State| {
            let mut working = HashMap::new();
            let (children, _, _) =
                read_packages(std::slice::from_ref(&state), &mut working, Instant::now());
            children.child("K2").is_none()
        };
        let plan_open = || {
            let mut state = State::of("K2");
            state.turned = true;
            state.todos = vec![its_own_row(true)];
            state
        };
        let mut stopped = plan_open();
        stopped.stopped = true;
        assert!(ends_it(stopped), "this bridge stopped it");
        let mut closed = plan_open();
        closed.closed = Some("the daemon closed the session".into());
        assert!(ends_it(closed), "its daemon closed the connection");
        let mut boot_failed = plan_open();
        boot_failed.boot_failed = Some("its daemon's boot failed".into());
        assert!(ends_it(boot_failed), "its session can never run");
        let mut failed = plan_open();
        failed.turn = Turn::Failed("the provider refused".into());
        assert!(ends_it(failed), "its turn ended in a failure");
    }

    /// A package whose head has not seen a turn yet is one that is STARTING, not one that ended: a
    /// wait attached in the moment between `leticode_start` and the package's first turn must not
    /// read as met.
    #[test]
    fn a_package_that_has_not_run_a_turn_yet_is_still_a_child() {
        let mut starting = State::of("K2");
        starting.turned = false;
        let mut working = HashMap::new();
        let (children, _, _) = read_packages(
            std::slice::from_ref(&starting),
            &mut working,
            Instant::now(),
        );
        assert!(
            children.child("K2").is_some(),
            "a head that has run no turn is a package opening: {children:?}"
        );
    }

    /// A row a head filed lands on the operator's half once, is written through to the store, and
    /// the file is gone; a row already on the board is not added twice.
    #[test]
    fn a_row_filed_from_a_head_joins_the_board_once() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-seat-filed-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("sessions.db");
        let opened = Store::open(&path).expect("the store");
        opened
            .put_seat_todos("lab/cc-1", &[row("already here", TodoStatus::Pending)])
            .expect("the board");
        let heads = Arc::new(Mutex::new(HashMap::new()));
        let seat = Seat::new("cc@x", "lab/cc-1", path.clone(), heads);
        assert!(seat.adopt_filed().is_empty(), "nothing filed yet");
        file_row(&path, "lab/cc-1", "rerun the gate (from host#4)").expect("filed");
        file_row(&path, "lab/cc-1", "already here").expect("filed");
        let notes = seat.adopt_filed();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("rerun the gate"), "{notes:?}");
        let rows = seat.rows();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(
            rows.iter()
                .any(|r| r.content == "rerun the gate (from host#4)"
                    && r.by == letibot_tokencore::store::TodoBy::Operator)
        );
        let stored = opened.seat_todos("lab/cc-1").expect("the stored board");
        assert_eq!(stored.len(), 2, "written through: {stored:?}");
        assert!(seat.adopt_filed().is_empty(), "each file is taken once");
        let left = std::fs::read_dir(filed_dir(&path, "lab/cc-1"))
            .expect("dir")
            .count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A state the operator moved from a head (`PATCH /v1/seats/{id}/todos`) is one file too: on
    /// their own row it moves the state and says so once; the model's row is not theirs to move,
    /// and a repeat of a state already there is no news.
    #[test]
    fn a_state_moved_from_a_head_lands_on_the_operators_row_once() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-seat-moved-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("sessions.db");
        let opened = Store::open(&path).expect("the store");
        let mut theirs = row("review the routes", TodoStatus::Pending);
        theirs.by = TodoBy::Operator;
        opened
            .put_seat_todos(
                "lab/cc-1",
                &[theirs, row("write the parser", TodoStatus::InProgress)],
            )
            .expect("the board");
        let heads = Arc::new(Mutex::new(HashMap::new()));
        let seat = Seat::new("cc@x", "lab/cc-1", path.clone(), heads);

        file_move(&path, "lab/cc-1", "write the parser", TodoStatus::Completed).expect("filed");
        file_move(
            &path,
            "lab/cc-1",
            "review the routes",
            TodoStatus::Completed,
        )
        .expect("filed");
        file_move(
            &path,
            "lab/cc-1",
            "review the routes",
            TodoStatus::Completed,
        )
        .expect("filed");
        let notes = seat.adopt_filed();
        assert_eq!(
            notes.len(),
            1,
            "the operator's row once, the model's never: {notes:?}"
        );
        assert!(
            notes[0].starts_with("[done] the operator marked \"review the routes\""),
            "{notes:?}"
        );
        let rows = seat.rows();
        assert!(
            rows.iter()
                .any(|r| r.content == "review the routes" && r.status == TodoStatus::Completed),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.content == "write the parser" && r.status == TodoStatus::InProgress),
            "the model's row is the model's: {rows:?}"
        );
        let stored = opened.seat_todos("lab/cc-1").expect("the stored board");
        assert!(
            stored
                .iter()
                .any(|r| r.content == "review the routes" && r.status == TodoStatus::Completed),
            "written through: {stored:?}"
        );
        assert!(seat.adopt_filed().is_empty(), "each file is taken once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The operator answers a seat's question in a head, which writes the seat's STORE; the board
    /// in this process adopts it, once, and the note it returns is what wakes the session. A row
    /// the store has an answer for but this board never asked is not written.
    #[test]
    fn an_answer_written_in_a_head_is_adopted_from_the_store_once() {
        let dir = std::env::temp_dir().join(format!(
            "letibot-seat-adopt-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("sessions.db");
        // The store is the daemon's file and the bridge never makes one: the fixture does.
        let opened = Store::open(&path).expect("the store");
        let mut asked = row(
            "hand the lab1 hosts to another project",
            TodoStatus::Pending,
        );
        asked.needs = vec![TodoNeed::Operator {
            question: "hand them over?".into(),
            options: vec!["go ahead".into(), "hold".into()],
        }];
        opened
            .put_seat_todos("cc@stroppy-io", std::slice::from_ref(&asked))
            .expect("the board");

        let heads = Arc::new(Mutex::new(HashMap::new()));
        let seat = Seat::new("cc@stroppy-io", "cc@stroppy-io", path.clone(), heads);
        assert_eq!(seat.rows().len(), 1);
        assert!(seat.adopt_answers().is_empty(), "nothing is answered yet");

        // The daemon's answer, exactly as `letibot_harnessd::seat_asks` writes it.
        let mut answered = asked.clone();
        answered.needs = vec![TodoNeed::Answered {
            question: "hand them over?".into(),
            reply: "the operator chose \"hold\"".into(),
            ask: None,
        }];
        opened
            .put_seat_todos("cc@stroppy-io", std::slice::from_ref(&answered))
            .expect("the answer");

        let notes = seat.adopt_answers();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].starts_with("[answer] on \"hand the lab1"),
            "{notes:?}"
        );
        assert!(
            notes[0].contains("the row no longer waits on the operator")
                || notes[0].contains("The row no longer waits on the operator"),
            "{notes:?}"
        );
        assert!(
            seat.adopt_answers().is_empty(),
            "an answer already adopted is not written twice"
        );
        // The row is out of the plan check now, and the seat can start it.
        let said = a_pass(
            &mut TodoNagClock::with_window(Duration::from_millis(50)).keyed_by_plan(),
            &seat.rows(),
            &ChildSessions::none(),
            &RunningJobs::none(),
            true,
            Instant::now(),
            Instant::now() + Duration::from_millis(50),
        )
        .expect("the check is due")
        .expect("the row is open work again");
        assert!(said.contains("hand the lab1 hosts"), "{said}");
        assert!(!said.contains("parked"), "{said}");

        // A row the store has an answer for that this board never asked stays as it is.
        let mut never = row("a row nobody asked about", TodoStatus::Pending);
        never.needs = vec![TodoNeed::Operator {
            question: "another question?".into(),
            options: vec!["yes".into(), "no".into()],
        }];
        let mut stray = never.clone();
        stray.needs = vec![TodoNeed::Answered {
            question: "a question this board never asked".into(),
            reply: "the operator chose \"yes\"".into(),
            ask: None,
        }];
        opened
            .put_seat_todos("cc@stroppy-io", &[answered.clone(), stray, never])
            .expect("the stray answer");
        assert!(
            seat.adopt_answers().is_empty(),
            "an answer to a question this board does not hold open is not taken"
        );
    }

    /// Twenty package jobs starting and ending over one unchanged seat plan are ONE check: the
    /// notice names them, so the sentence moves, and the plan it is about does not.
    #[test]
    fn twenty_package_jobs_starting_and_ending_say_one_unchanged_plan_once() {
        let window = Duration::from_millis(200);
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let rows = vec![row("ship the pane", TodoStatus::InProgress)];
        let packages = ChildSessions::none().running(
            "K1",
            RunningChild {
                age: Duration::from_secs(60),
                quiet_for: Some(Duration::from_secs(1)),
                working: true,
                unknown: None,
                older_daemon: None,
            },
        );
        let t0 = Instant::now();
        let first = a_pass(
            &mut clock,
            &rows,
            &packages,
            &RunningJobs::none(),
            true,
            t0,
            t0 + window,
        )
        .expect("the check is due")
        .expect("there is work to name");
        assert!(first.contains("ship the pane"), "{first}");

        for n in 0..20 {
            let handle = format!("j{}", 83500 + n);
            let jobs = RunningJobs::none()
                .running(handle.clone())
                .of_package(handle, "K1");
            let now = t0 + window + Duration::from_millis(1 + n);
            assert_eq!(
                a_pass(&mut clock, &rows, &packages, &jobs, true, t0, now),
                None,
                "a package's job starting or ending said the seat's plan again"
            );
        }

        // And a plan that MOVES is news at once - the row that was only in progress gains a
        // second one beside it.
        let grown = vec![
            row("ship the pane", TodoStatus::InProgress),
            row("and the thing after it", TodoStatus::Pending),
        ];
        assert!(
            a_pass(
                &mut clock,
                &grown,
                &packages,
                &RunningJobs::none(),
                true,
                t0,
                t0 + window + Duration::from_millis(30)
            )
            .is_some(),
            "a plan that moved is asked about"
        );
    }

    /// The other check that names no act: a plan whose only row waits on something outside
    /// letibot, asked about again once its quiet window closes. The seat's model cannot answer that
    /// from a cold turn, and spends its whole prompt reading the question.
    #[test]
    fn a_seat_asking_again_for_an_outside_wait_is_left_alone_too() {
        let window = Duration::from_millis(50);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(0))
            .unwrap_or(0);
        let mut waiting = row(
            "ship it once the fork's CI is green",
            TodoStatus::InProgress,
        );
        waiting.needs = vec![TodoNeed::External {
            what: "the fork's CI".into(),
            // A hundred ms short of the two-hour quiet window: the clock arms the re-ask at its end
            // plus a second of drift, so a pass at two seconds is that re-ask.
            since_ms: Some(now_ms - (2 * 3_600_000 - 100)),
        }];
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let t0 = Instant::now();
        assert_eq!(
            a_pass(
                &mut clock,
                &[waiting.clone()],
                &ChildSessions::none(),
                &RunningJobs::none(),
                true,
                t0,
                t0 + window,
            ),
            None,
            "the premise: the re-ask is not due while its window holds"
        );
        let said = a_pass(
            &mut clock,
            &[waiting],
            &ChildSessions::none(),
            &RunningJobs::none(),
            true,
            t0,
            t0 + Duration::from_secs(2),
        )
        .expect("the re-ask is due");
        assert_eq!(said, None, "a re-asked wait wakes nobody: {said:?}");
    }

    /// The coordinator seat's loop, measured live on 12-31: nine `NOTHING can start` checks in nine
    /// minutes over fourteen rows that never moved, one whole prompt each. What moved between them
    /// was an outside wait's doubling window and a child's quiet minutes - numbers in a sentence the
    /// seat had already read. A seat is nagged once per change of its PLAN: the same plan is said
    /// again on the ladder and not at every crossing, however many rows wait on something outside.
    #[test]
    fn a_plan_the_seat_has_read_is_not_said_again_while_the_reasks_come_round() {
        let window = Duration::from_secs(10);
        // The wall clock, so the outside wait's doubling instants land where the passes do: the wait
        // is lapsed (so its row is askable at all) and crosses nothing until `end`.
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| u64::try_from(d.as_millis()).unwrap_or(0))
            .unwrap_or(0);
        let end = 25_000;
        let mut land = row("land the patch", TodoStatus::InProgress);
        land.needs = vec![
            TodoNeed::Row {
                content: "run the gate".into(),
            },
            // A package quiet past its room to breathe: the one wait here that is not rooted, which
            // is why the sentence is NOTHING-can-start rather than the quiet `waiting:` re-ask.
            TodoNeed::Child { id: "K1".into() },
            TodoNeed::External {
                what: "the fork's CI".into(),
                since_ms: Some(wall - (6 * 3_600_000 - end)),
            },
        ];
        let gate = TodoItem {
            needs: vec![TodoNeed::Child { id: "K1".into() }],
            ..row("run the gate", TodoStatus::Pending)
        };
        let rows = vec![land, gate];
        // The package, quiet for `minutes`: over its room to breathe at every value here, so the
        // plan's reading does not move. The minutes are what the notice's LINE says, and nothing
        // else - which is the whole difference between the sentence and the plan.
        let quiet_for = |minutes: u64| {
            ChildSessions::none().running(
                "K1",
                RunningChild {
                    age: Duration::from_secs((minutes + 3) * 60),
                    quiet_for: Some(Duration::from_secs(minutes * 60)),
                    working: false,
                    unknown: None,
                    older_daemon: None,
                },
            )
        };
        let ms = |n: u64| Duration::from_millis(n);
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let t0 = Instant::now();
        // Was the seat woken with a sentence? A pass that said nothing and a pass that was not due
        // are the same thing to a seat: no turn, no prompt.
        let woke = |clock: &mut TodoNagClock, children: &ChildSessions, active: u64, now: u64| {
            a_pass(
                clock,
                &rows,
                children,
                &RunningJobs::none().at(wall + now),
                true,
                t0 + ms(active),
                t0 + ms(now),
            )
            .is_some_and(|said| said.is_some())
        };

        let first = a_pass(
            &mut clock,
            &rows,
            &quiet_for(40),
            &RunningJobs::none().at(wall + 10_000),
            true,
            t0,
            t0 + window,
        )
        .expect("the first check is due")
        .expect("the plan has something to say");
        assert!(first.contains("NOTHING can start"), "{first}");

        // The seat's turn ends 20 s after its last tool call, which is straddling the crossing at
        // `end`, and the ladder is a whole window off: the plan is the two rows it just read.
        assert!(
            !woke(&mut clock, &quiet_for(41), 19_000, 24_000),
            "an outside wait's doubling window said the seat's own plan back to it"
        );
        // And again with the child two minutes more silent, which is a number in one bullet.
        assert!(
            !woke(&mut clock, &quiet_for(42), 26_000, 28_000),
            "a child's quiet minutes were taken for the plan moving"
        );

        // The package ENDS. Its wait is met, `run the gate` can start, and that is the plan moving:
        // said at the base window, as the first time was.
        assert!(
            woke(&mut clock, &ChildSessions::none(), 40_000, 50_000),
            "the wait ending is news the seat has not read"
        );
    }

    /// A plan parked on the operator wakes the seat with nothing, and is never called
    /// NOTHING-can-start. A seat with one free row keeps the ordinary check.
    #[test]
    fn a_seat_parked_on_the_operator_is_left_alone_and_never_told_nothing_can_start() {
        let window = Duration::from_millis(50);
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let mut asked = row(
            "hand the lab1 hosts to another project",
            TodoStatus::Pending,
        );
        asked.needs = vec![TodoNeed::Operator {
            question: "hand them over now?".into(),
            options: vec!["go ahead".into(), "hold".into()],
        }];
        let mut after = row("drain the background jobs", TodoStatus::Pending);
        after.needs = vec![TodoNeed::Row {
            content: asked.content.clone(),
        }];
        let rows = vec![asked.clone(), after.clone()];
        let t0 = Instant::now();
        let said = a_pass(
            &mut clock,
            &rows,
            &ChildSessions::none(),
            &RunningJobs::none(),
            true,
            t0,
            t0 + window,
        )
        .expect("the check is due");
        assert_eq!(said, None, "a parked plan wakes nobody: {said:?}");
        // And no later pass says it again while the plan has not moved.
        for n in 1..=5 {
            assert_eq!(
                a_pass(
                    &mut clock,
                    &rows,
                    &ChildSessions::none(),
                    &RunningJobs::none(),
                    true,
                    t0,
                    t0 + window * (1 + n),
                ),
                None,
                "pass {n} woke a parked plan"
            );
        }

        // One free row is the ordinary check: the seat is asked about it, and not told it is parked.
        let free = vec![asked, after, row("write the notes", TodoStatus::Pending)];
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let said = a_pass(
            &mut clock,
            &free,
            &ChildSessions::none(),
            &RunningJobs::none(),
            true,
            t0,
            t0 + window,
        )
        .expect("the check is due")
        .expect("there is a row to name");
        assert!(said.contains("write the notes"), "{said}");
        assert!(!said.contains("parked"), "{said}");
    }

    /// A head whose daemon is from a NEWER build, or that skipped frames this build could not read,
    /// is not a head that ended its turn: its package is still a child, and a row waiting on it is
    /// never told it waits on nothing. An OLDER daemon is the other skew, and is read.
    #[test]
    fn a_package_whose_head_could_not_be_read_is_never_read_as_idle() {
        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut skewed = State::of("s-pkg");
        // A daemon one protocol AHEAD of this bridge: the direction is its number, not the sentence.
        skewed.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION + 1);
        skewed.skew = Some("this bridge speaks 67 and the daemon 68".into());
        let mut skipped = State::of("s-pkg");
        skipped.unreadable = 3;
        for mut state in [skewed, skipped] {
            state.turn = Turn::Idle;
            let mut working = HashMap::new();
            let (children, jobs, _) = read_packages(std::slice::from_ref(&state), &mut working, t0);
            let package = children
                .child("s-pkg")
                .unwrap_or_else(|| panic!("{:?} read a working package as ended", state.skew));
            assert!(package.unknown.is_some(), "and says why");
            assert_eq!(child_doing(package), ChildDoing::Unknown);
            assert!(
                has_room_to_breathe(package),
                "nothing here may steer a child it cannot read"
            );

            let mut waiting = row("R162 package the nags", TodoStatus::InProgress);
            waiting.needs = vec![TodoNeed::Child { id: "s-pkg".into() }];
            let rows = vec![waiting];
            let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
            let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
            assert!(
                !matches!(&said, Some(Some(text)) if text.contains("waits on nothing")),
                "a package nobody could read is not a wait that ended: {said:?}"
            );
            assert!(said.is_none(), "so the check says nothing: {said:?}");
        }
    }

    /// A bridge inside a session's own Claude Code: the daemon wrote the task's start and its end
    /// into the session's job rows, so the wait opens on the first and is freed by the second.
    #[test]
    fn a_claude_code_task_the_daemon_saw_end_frees_its_wait() {
        let dir = std::env::temp_dir().join(format!("seat-session-task-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("sessions.db");
        let store = Store::open(&path).expect("the store");
        store
            .put_session(&letibot_tokencore::store::SessionRecord {
                id: "s-1".into(),
                title: None,
                model_id: "claude".into(),
                dialect_sha: String::new(),
                workspace_root: dir.display().to_string(),
                owner: "t".into(),
                approvers: Vec::new(),
                role: None,
                parent_session_id: None,
            })
            .expect("the session");
        let task = |state: &str| {
            store
                .put_job(
                    "s-1",
                    &JobRecord {
                        handle: "a6f211fc1".into(),
                        command: "tiny agent".into(),
                        how: "Claude Code subagent".into(),
                        state: state.into(),
                        produced: 0,
                        elapsed_ms: 5,
                        redirect: None,
                    },
                )
                .expect("the job row");
        };
        task("running");
        let heads = Arc::new(Mutex::new(HashMap::new()));
        let seat =
            Seat::new("s-1", "lab/s-1", path.clone(), heads).speaking_for(Some("s-1".into()));
        seat.write(&json!({
            "todos": [{"content": "read the agent", "status": "in_progress"}],
            "wait_on": [{"content": "read the agent", "job": "a6f211fc1"}],
        }))
        .expect("a wait on the session's own task");
        assert_eq!(
            seat.rows()[0].needs,
            vec![TodoNeed::Job {
                handle: "a6f211fc1".into()
            }]
        );
        assert!(seat.free_waits().is_none(), "the task still runs");
        task("completed");
        let said = seat.free_waits().expect("the ending is said");
        assert!(said.contains("a6f211fc1 ended (completed)"), "{said}");
        assert!(seat.rows()[0].needs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A row with several waits is quiet while any one of them is still running. Its dead pid and
    /// its ended job say nothing about the third, and a handle missing from a snapshot that skipped
    /// frames is unknown - not ended.
    #[test]
    fn a_row_with_several_waits_is_quiet_until_the_last_one_ends() {
        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut waited = row("the soak, the gate and the build", TodoStatus::InProgress);
        waited.needs = vec![
            TodoNeed::Pid {
                pid: 4_000_000,
                start: 1,
            },
            TodoNeed::Job {
                handle: "j1".into(),
            },
            TodoNeed::Job {
                handle: "j2".into(),
            },
        ];
        let rows = vec![waited];
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let mut working = HashMap::new();

        // The head is skewed to a NEWER daemon, so the job list the seat reads never arrived: j2 is
        // running and invisible, and an absence is not an ending.
        let mut skewed = State::of("s-pkg");
        skewed.daemon_protocol = Some(letibot_sessionlog::protocol::PROTOCOL_VERSION + 1);
        skewed.skew = Some("this bridge speaks 67 and the daemon 68".into());
        let (children, jobs, _) = read_packages(std::slice::from_ref(&skewed), &mut working, t0);
        assert!(jobs.is_uncertain(), "a list that was skipped is not a list");
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            !matches!(&said, Some(Some(text)) if text.contains("the soak")),
            "a wait nobody could read was taken for one that ended: {said:?}"
        );

        // The head reads cleanly and lists j2: still quiet, and for the job's own reason.
        let mut clean = State::of("s-pkg");
        clean.jobs_open.insert("j2".into());
        let (children, jobs, _) = read_packages(std::slice::from_ref(&clean), &mut working, t0);
        assert!(jobs.is_running("j2"));
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            !matches!(&said, Some(Some(text)) if text.contains("the soak")),
            "the last one is still running: {said:?}"
        );

        // j2 ends, and now the LAST of the row's waits has ended: the row is work, and asked about.
        let over = State::of("s-pkg");
        let (children, jobs, _) = read_packages(std::slice::from_ref(&over), &mut working, t0);
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            matches!(&said, Some(Some(text)) if text.contains("the soak, the gate and the build")),
            "every wait has ended, so the row is work: {said:?}"
        );
    }

    /// The reconnect: a head that has just re-attached holds an EMPTY job list because it has not
    /// fetched it yet (`seed()` asks; the answer has not landed), and an absence in a list not yet
    /// fetched is not an ending. A row waiting on one of those handles is read as still waiting - the
    /// same reading a skipped frame gives, for the same reason.
    #[test]
    fn a_head_that_has_not_fetched_its_job_list_yet_is_not_read_as_one_whose_jobs_ended() {
        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut waited = row("the soak", TodoStatus::InProgress);
        waited.needs = vec![TodoNeed::Job {
            handle: "j2".into(),
        }];
        let rows = vec![waited];
        let mut working = HashMap::new();

        let reattached = State::of("s-pkg").blind_to_jobs();
        assert!(
            reattached.jobs_open.is_empty(),
            "a fresh connection holds no list"
        );
        let (children, jobs, blind) =
            read_packages(std::slice::from_ref(&reattached), &mut working, t0);
        assert!(
            jobs.is_uncertain(),
            "an absence in a list not yet fetched is not an ending"
        );
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            said.is_none(),
            "the row is named on a wait the reading never saw: {said:?}"
        );

        // The answer lands: the same EMPTY list, and now the reading is a list. That is the whole
        // difference between "no jobs" and "has not looked", and it is in the signature - so the
        // check re-arms when the list arrives instead of staying parked on the blind reading.
        let looked = State::of("s-pkg");
        assert!(looked.jobs_seen, "a hand-stated reading is a whole one");
        let (children, jobs, whole) =
            read_packages(std::slice::from_ref(&looked), &mut working, t0);
        assert!(
            !jobs.is_uncertain(),
            "an empty list that was fetched is a fact"
        );
        assert_ne!(
            blind, whole,
            "the list's arrival is a change in the reading"
        );
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            matches!(&said, Some(Some(text)) if text.contains("the soak")),
            "the wait has ended for good now, so the row is work again: {said:?}"
        );
    }

    /// Seen live with no protocol skew: a package between turns reported `jobs_open: []` while its
    /// `waiting_on` named a job and a child and its activity was busy. The daemon's own answer is
    /// the last word - a package the worker is sitting on has not finished.
    #[test]
    fn a_package_between_turns_the_daemon_says_it_is_waiting_on_is_still_a_child() {
        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut state = State::of("s-1794-pkg");
        // The snapshot as the seat read it: nothing in the job table, nothing asked, and the
        // daemon saying it is at work on a job and a child.
        state.activity = Activity::of(vec![
            Waiting::Job("j85996".into()),
            Waiting::Child("s-1794-sub-1".into()),
        ]);
        assert!(state.jobs_open.is_empty(), "the host's table held nothing");
        assert!(state.asks.is_empty(), "and nothing was asked");
        assert!(matches!(state.turn, Turn::Idle), "between turns");

        let mut working = HashMap::new();
        let (children, jobs, _) = read_packages(std::slice::from_ref(&state), &mut working, t0);
        let package = children
            .child("s-1794-pkg")
            .expect("a package the worker is sitting on has not finished");
        assert!(
            package.unknown.is_none(),
            "no skew here: this is the daemon's word"
        );
        assert!(
            has_room_to_breathe(package),
            "and it is out of the check's hands"
        );

        let mut waiting = row("R162 package the nags", TodoStatus::InProgress);
        waiting.needs = vec![TodoNeed::Child {
            id: "s-1794-pkg".into(),
        }];
        let rows = vec![waiting];
        let mut clock = TodoNagClock::with_window(window).keyed_by_plan();
        let said = a_pass(&mut clock, &rows, &children, &jobs, true, t0, t0 + window);
        assert!(
            said.is_none(),
            "a package still at work is not a wait that ended: {said:?}"
        );
    }

    /// A daemon on a socket that answers this bridge's attach with a `Hello` on `protocol` and then
    /// says `lines`: the frames a daemon of that build sends, spelled the way THIS build spells
    /// them, so they carry every field the current protocol adds. The head attaches the way the
    /// seat attaches to a package, and the fake stays up until the head goes.
    fn a_daemon_on(tag: &str, session: &str, protocol: u32, lines: Vec<String>) -> Head {
        use letibot_sessionlog::protocol::ServerFrame;
        use std::io::{BufRead, BufReader, Write};
        let socket = letibot_sessionlog::testing::scratch_root()
            .join(format!("bridge-{tag}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        let said = session.to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut theirs = BufReader::new(stream.try_clone().expect("clone")).lines();
            let _attach = theirs.next();
            let hello = ServerFrame::Hello {
                protocol_version: protocol,
                session_id: said.clone(),
                head_id: "h1".into(),
                dropped: 0,
                snapshot: Some(Box::new(
                    letibot_sessionlog::view::SessionView::new(
                        said.clone(),
                        letibot_sessionlog::view::ViewBounds::default(),
                    )
                    .snapshot(0, 0),
                )),
                resumed_from: None,
                scrubbed: letibot_sessionlog::ScrubReport::default(),
                wiring: letibot_sessionlog::SessionWiring::default(),
                sessions: Vec::new(),
            };
            let _ = writeln!(stream, "{}", serde_json::to_string(&hello).unwrap());
            for line in lines {
                let _ = writeln!(stream, "{line}");
            }
            while theirs.next().is_some() {}
        });
        let d = crate::daemon::Daemon {
            workspace: socket.clone(),
            key: "k".into(),
            socket,
            log: Default::default(),
            store: Default::default(),
            placement: None,
            started: false,
        };
        Head::attach(&d, session).expect("attach")
    }

    /// One event off a daemon of that build, on the wire as this build writes it.
    fn an_event(session: &str, seq: u64, event: letibot_sessionlog::event::SessionEvent) -> String {
        serde_json::to_string(&letibot_sessionlog::protocol::ServerFrame::Event(
            letibot_sessionlog::event::Envelope {
                session_id: session.into(),
                seq,
                ts: letibot_sessionlog::event::now_ms(),
                event,
            },
        ))
        .unwrap()
    }

    /// The answer to `ListJobs` with nothing running: the head has LOOKED, so an absence in its list
    /// is a fact and not a question still open. A head that never fetched it reads every job wait as
    /// still waiting - which is right and is not what this test is about.
    fn a_jobs_frame(session: &str) -> String {
        serde_json::to_string(&letibot_sessionlog::protocol::ServerFrame::Jobs {
            session_id: session.into(),
            jobs: vec![],
            monitors: vec![],
            seq: 0,
        })
        .unwrap()
    }

    /// After a deploy a child daemon runs the older build until it restarts, and this bridge reads
    /// every frame an older daemon sends. The skew is a note on a whole reading, never a gap: a
    /// moving child is not spoken about, and when the board does speak it names both builds and the
    /// restart.
    #[test]
    fn a_child_on_an_older_daemon_is_read_and_its_row_names_the_skew() {
        let n = letibot_sessionlog::protocol::PROTOCOL_VERSION;
        let h = a_daemon_on(
            "r407-older",
            "s-pkg",
            n - 2,
            vec![
                an_event("s-pkg", 1, letibot_sessionlog::testing::turn_started("t1")),
                a_jobs_frame("s-pkg"),
            ],
        );
        let end = Instant::now() + Duration::from_secs(10);
        // BOTH frames: the turn, and the answer to `ListJobs`. The reading is not whole until the list
        // lands, and this test is about a whole reading on an older build - a head still
        // waiting on its list reads every job as possibly running, which would make the assertions
        // below true for the wrong reason.
        let mut state = h.snapshot();
        while state.turn != Turn::Running || !state.jobs_seen {
            assert!(
                Instant::now() < end,
                "the turn never started, or the job list never landed, under this head: {state:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
            state = h.snapshot();
        }
        assert_eq!(state.daemon_protocol, Some(n - 2), "said by its Hello");
        assert_eq!(
            state.unreadable, 0,
            "nothing an older daemon sends is unreadable here"
        );
        drop(h);

        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let half_an_hour = Duration::from_secs(31 * 60);
        let mut waiting = row("R407 package", TodoStatus::InProgress);
        waiting.needs = vec![TodoNeed::Child { id: "s-pkg".into() }];
        let rows = vec![waiting];

        // Moving: its turn in flight and its last word ten seconds ago. The check does not speak
        // about a moving child, and that silence is the whole of "not a stall" - the sighting's
        // row was drawn only because a child nobody could read counts its silence from its AGE, and
        // so runs out of room to breathe whatever it is doing.
        let mut working = HashMap::new();
        working.insert(
            "s-pkg".into(),
            Working {
                since: t0 - half_an_hour,
                last_seq: state.seq,
                last_change: t0 - Duration::from_secs(10),
            },
        );
        let (children, jobs, _) = read_packages(std::slice::from_ref(&state), &mut working, t0);
        let package = children
            .child("s-pkg")
            .expect("a turn in flight is a child");
        assert!(
            package.unknown.is_none(),
            "an older daemon's frames are all read: {package:?}"
        );
        assert_eq!(
            package.older_daemon,
            Some((n - 2, n)),
            "and it carries the skew as the note it is"
        );
        assert_eq!(child_doing(package), ChildDoing::Working, "{package:?}");
        assert!(
            !jobs.is_uncertain(),
            "and its job list is a list, not a guess"
        );
        let said = a_pass(
            &mut TodoNagClock::with_window(window).keyed_by_plan(),
            &rows,
            &children,
            &jobs,
            true,
            t0,
            t0 + window,
        );
        assert!(
            said.is_none(),
            "a moving child is not spoken about: {said:?}"
        );

        // Quiet for half an hour: now the board speaks, and what it says is the evidence with the
        // skew beside it - both builds, and the restart that ends it. Never *cannot say*: the
        // reading is whole, so a child this quiet is worth a look on any build.
        working.insert(
            "s-pkg".into(),
            Working {
                since: t0 - half_an_hour,
                last_seq: state.seq,
                last_change: t0 - half_an_hour,
            },
        );
        let (children, jobs, _) = read_packages(std::slice::from_ref(&state), &mut working, t0);
        let package = children.child("s-pkg").expect("still a child");
        assert!(package.unknown.is_none(), "and still read: {package:?}");
        let said = a_pass(
            &mut TodoNagClock::with_window(window).keyed_by_plan(),
            &rows,
            &children,
            &jobs,
            true,
            t0,
            t0 + window,
        )
        .expect("the check is due")
        .expect("the row is named");
        assert!(
            said.contains(&format!("protocol {}", n - 2))
                && said.contains(&format!("this bridge on {n}")),
            "both builds, so nobody has to guess which is old: {said}"
        );
        assert!(
            said.contains("restarting") && said.contains("new build"),
            "and the act that ends it: {said}"
        );
        assert!(
            !said.contains("cannot say"),
            "a whole reading is never drawn as a gap in one: {said}"
        );
        assert!(
            !said.contains("skipped frames"),
            "and nothing was skipped: {said}"
        );
    }

    /// A frame this build truly could not read, on the same protocol, is a
    /// reading with a hole in it, and the board says so and waits. No skew is named, because there
    /// is none.
    #[test]
    fn a_frame_this_build_cannot_read_on_the_same_protocol_still_says_cannot_say() {
        let n = letibot_sessionlog::protocol::PROTOCOL_VERSION;
        let h = a_daemon_on(
            "r407-unreadable",
            "s-pkg",
            n,
            vec![r#"{"frame":"from_the_future"}"#.to_string()],
        );
        let end = Instant::now() + Duration::from_secs(10);
        while h.snapshot().unreadable == 0 {
            assert!(
                Instant::now() < end,
                "the unreadable line was never counted"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let state = h.snapshot();
        assert_eq!(state.daemon_protocol, Some(n), "the same protocol");
        assert!(state.skew.is_none(), "so no skew to name");
        drop(h);

        let window = Duration::from_millis(50);
        let t0 = Instant::now();
        let mut working = HashMap::new();
        // Half an hour old and never read: the one shape in which the board speaks about it.
        working.insert(
            "s-pkg".into(),
            Working {
                since: t0 - Duration::from_secs(31 * 60),
                last_seq: 0,
                last_change: t0,
            },
        );
        let (children, jobs, _) = read_packages(std::slice::from_ref(&state), &mut working, t0);
        let package = children
            .child("s-pkg")
            .expect("unread is a child, never ended");
        assert!(package.unknown.is_some(), "and says why");
        assert!(
            package.older_daemon.is_none(),
            "no older build to note: {package:?}"
        );
        assert_eq!(child_doing(package), ChildDoing::Unknown);
        assert!(
            jobs.is_uncertain(),
            "its job list cannot vouch for an absence"
        );

        let mut waiting = row("R407 package", TodoStatus::InProgress);
        waiting.needs = vec![TodoNeed::Child { id: "s-pkg".into() }];
        let rows = vec![waiting];
        let said = a_pass(
            &mut TodoNagClock::with_window(window).keyed_by_plan(),
            &rows,
            &children,
            &jobs,
            true,
            t0,
            t0 + window,
        )
        .expect("the check is due")
        .expect("the row is named");
        assert!(
            said.contains("cannot say whether it is stuck"),
            "a hole in the reading is still said as one: {said}"
        );
        assert!(
            said.contains("skipped frames it could not read"),
            "and as the skip it is: {said}"
        );
        assert!(
            !said.contains("restarting"),
            "no build to restart into: {said}"
        );
    }

    /// A pid edge a head wrote without a start time is a wait on the process's number alone: it
    /// must read as still up, not as an ending, or the first pass frees a row nobody saw finish.
    #[test]
    fn a_pid_edge_with_no_start_time_is_not_read_as_ended() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30; :")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let info = procs::read(child.id()).expect("the sleeper is in the table");
        let edge = |start| {
            let mut r = row("the soak", TodoStatus::InProgress);
            r.needs = vec![TodoNeed::Pid {
                pid: info.pid,
                start,
            }];
            pid_readings(&[r])
        };
        assert_eq!(
            edge(0),
            vec![((info.pid, 0), true)],
            "no start time, still up"
        );
        assert_eq!(
            edge(info.start),
            vec![((info.pid, info.start), true)],
            "the pair says the same"
        );
        assert_eq!(
            edge(info.start + 1),
            vec![((info.pid, info.start + 1), false)],
            "another process at that number is not this one"
        );
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            edge(0),
            vec![((info.pid, 0), false)],
            "an exit is the ending"
        );
    }
}
