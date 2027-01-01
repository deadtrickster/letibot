//! The idle plan check: when a board is asked about, and what it is told. A harnessd session and
//! the bridge's Claude Code seat both serve it, so the schedule lives beside the board it reads
//! and neither keeps a second copy of the rule.
use std::time::{Duration, Instant};

use letibot_tokencore::store::TodoItem;

use super::{
    ChildSessions, RunningJobs, queue_review_in_flight, unfinished_plan,
    waits_on_a_child_with_room_to_breathe, waits_on_a_running_job, waits_on_an_undigested_ending,
    waits_on_another_board, waits_on_something_external, waits_on_the_room,
    when_a_queue_reviewer_goes_quiet, when_a_waited_process_is_read_again,
    when_a_young_child_grows_up, when_an_ending_is_digested, when_an_external_wait_is_reasked,
};

/// How long a session sits IDLE before the unfinished-plan check is sent. The operator's scheduling
/// *"send it when model is idling"*, and *"certainly not after my message."* A minute of silence is
/// the signal that nobody is waiting, any turn re-arms it, and it is the base every repeat doubles.
pub const TODO_NAG_AFTER: Duration = Duration::from_secs(60);

/// How long after the operator ADDS a row the check comes due - shorter than [`TODO_NAG_AFTER`]
/// because a person who has just added a row is not reading anything. Ten and not zero: three
/// rows added in a row finish inside it. Applied only where the window it replaces is longer.
pub const OPERATOR_ADD_NAG_AFTER: Duration = Duration::from_secs(10);

/// The ceiling on the repeat's interval - how long a stalled plan may go unmentioned. Every
/// check is a real model call, so the interval doubles per delivery and stops here: about twenty in
/// nine hours, which is a session reminded rather than shouted at or left alone.
pub const NAG_REPEAT_CAP: Duration = Duration::from_secs(30 * 60);

/// How often the queue's census is said again - two hours. It is NOT the plan's ladder: a stuck
/// queue is not a stalled plan, and the rate is chosen against the queue's own units.
pub const STUCK_REPEAT: Duration = Duration::from_secs(2 * 60 * 60);

/// The clock's four numbers: the idle window before the plan check, the shortest re-arm an
/// operator add earns, the ceiling a repeated check retreats to, and the census interval. `[nag]`
/// and `[queue]` in `leticode.toml` set them; [`Default`] is the constants above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NagTimings {
    pub window: Duration,
    pub floor: Duration,
    pub cap: Duration,
    pub census_repeat: Duration,
}

impl Default for NagTimings {
    fn default() -> Self {
        NagTimings {
            window: TODO_NAG_AFTER,
            floor: OPERATOR_ADD_NAG_AFTER,
            cap: NAG_REPEAT_CAP,
            census_repeat: STUCK_REPEAT,
        }
    }
}

/// Whether a row is work the idle plan-check may speak about. A `Completed`, `Postponed` or
/// `Cancelled` row owes nothing
pub fn the_check_may_ask_about(
    row: &TodoItem,
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> bool {
    !matches!(
        row.status,
        letibot_tokencore::store::TodoStatus::Completed
            | letibot_tokencore::store::TodoStatus::Postponed
            // And the row the operator STRUCK OFF, for the same reason one word over: there is
            // nothing owed. `Cancelled` is not `Completed` - the row is the record of something
            // decided against - but the check's question is *what do you owe*, and the answer is nothing.
            | letibot_tokencore::store::TodoStatus::Cancelled
    ) && !waits_on_a_child_with_room_to_breathe(row, children)
        && !waits_on_a_running_job(row, jobs)
        && !waits_on_an_undigested_ending(row, jobs)
        // .B3: a merge queue's row is not nagged while its review is in flight.
        && !queue_review_in_flight(row, children)
        // And a room row is not nagged while the ROOM is working on the item - the daemon's
        // room pass puts a `TodoNeed::Room` edge on the row while the holder's beat is fresh and
        // takes it off in the pass that sees either end, so *does this row carry the edge* IS the fact.
        && !waits_on_the_room(row)
        // And a row waiting on ANOTHER board - a seat's, another session's - is quiet the same way:
        // the sweep frees it the moment that board finishes the row, so the edge is the fact.
        && !waits_on_another_board(row)
        // A wait on something outside the machine is quiet for a bounded window only: nothing
        // here can see it end, so past the window the row is asked about again.
        && !waits_on_something_external(row, jobs)
}

/// What a plan is, for a once-per-change rule that may not read the sentence: every row's words,
/// status and waits. A seat's notice also names its packages' jobs, but a package starting or
/// ending one is not the seat's plan moving.
pub fn the_plan_as_a_key(rows: &[TodoItem]) -> String {
    let mut key = String::new();
    for row in rows {
        key.push_str(row.content.trim());
        key.push('\u{1f}');
        key.push_str(&format!("{:?}", row.status));
        for need in &row.needs {
            key.push('\u{1f}');
            key.push_str(&format!("{need:?}"));
        }
        key.push('\u{1e}');
    }
    key
}

/// The plan as the idle check reads it - every row, minus the ones it may not speak about.
/// This is where a plan is narrowed, and deliberately the only place
pub fn the_plan_as_checked(
    rows: &[TodoItem],
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> Vec<TodoItem> {
    rows.iter()
        .filter(|row| the_check_may_ask_about(row, children, jobs))
        .cloned()
        .collect()
}

/// Should the idle check be armed for a plan of these ROWS, given what it was last NAGGED
/// with? The `moved` half of the schedule, as one predicate, so the rule can be tested
/// without a daemon
pub fn nag_should_arm(
    todos: &[TodoItem],
    nagged: Option<&str>,
    children: &ChildSessions,
    jobs: &RunningJobs,
) -> bool {
    // The two arguments are the two halves of one reading: `the_plan_as_checked` is what the
    // check may SPEAK about, and the board is what its edges RESOLVE against. Both come from the one
    // predicate, so nothing here is a second answer to what a plan is.
    let askable = the_plan_as_checked(todos, children, jobs);
    match unfinished_plan(&askable, todos, children, jobs) {
        Some(text) => nagged != Some(text.as_str()),
        None => false,
    }
}

/// The `nag_` input for one ask: the board, the rows the check may speak about, the clock's
/// numbers and the harness's own sentence. One place builds this document, so the daemon and the
/// built-in layer's own test are handed the same shape.
#[allow(clippy::too_many_arguments)] // one argument per thing the input carries, and none of them optional
pub fn the_nag_input(
    board: &[TodoItem],
    askable: &[TodoItem],
    text: &str,
    named: Option<&str>,
    clock: letibot_plugin::nag::Clock,
    children: &ChildSessions,
    jobs: &RunningJobs,
    now_ms: u64,
) -> letibot_plugin::nag::Input {
    let mut input = letibot_plugin::nag::Input::new(
        board
            .iter()
            .map(|row| a_row_in_the_input(row, children))
            .collect(),
        askable.iter().map(|row| row.content.clone()).collect(),
        clock,
        now_ms,
        text,
    );
    input.name = named.filter(|n| !n.is_empty()).map(str::to_string);
    // Only what a row actually waits on and that is still live: a handle this session is not
    // running says nothing a layer could pace itself by.
    for row in board {
        for need in &row.needs {
            match need {
                letibot_tokencore::store::TodoNeed::Job { handle } if jobs.is_running(handle) => {
                    input.jobs.push(handle.clone());
                }
                letibot_tokencore::store::TodoNeed::Child { id }
                    if children.child(id).is_some() =>
                {
                    input.children.push(id.clone());
                }
                _ => {}
            }
        }
    }
    input.jobs.sort_unstable();
    input.jobs.dedup();
    input.children.sort_unstable();
    input.children.dedup();
    input
}

/// One board row, in the nag hook's vocabulary.
fn a_row_in_the_input(row: &TodoItem, children: &ChildSessions) -> letibot_plugin::nag::Row {
    let by = match &row.by {
        letibot_tokencore::store::TodoBy::Model => "model".to_string(),
        letibot_tokencore::store::TodoBy::Operator => "operator".to_string(),
        letibot_tokencore::store::TodoBy::Queue => "queue".to_string(),
        // A parent's author string verbatim, as every other sentence about a row spells it.
        letibot_tokencore::store::TodoBy::Parent(author) => author.clone(),
        letibot_tokencore::store::TodoBy::Peer(handle) => format!("Peer {handle}"),
    };
    let waits = row.needs.iter().map(a_wait_in_words).collect();
    the_row(row, by, waits, queue_review_in_flight(row, children))
}

/// The row itself, so the shape above reads as one sentence.
fn the_row(
    row: &TodoItem,
    by: String,
    waits: Vec<String>,
    under_review: bool,
) -> letibot_plugin::nag::Row {
    letibot_plugin::nag::Row {
        id: row.content.clone(),
        content: row.content.clone(),
        status: format!("{:?}", row.status).to_lowercase(),
        by,
        waits,
        under_review,
    }
}

/// One need as `kind:target` - what a row waits on, flat enough to read and not a second
/// contract: the eligibility filter has already decided what the check may say.
fn a_wait_in_words(need: &letibot_tokencore::store::TodoNeed) -> String {
    use letibot_tokencore::store::TodoNeed as N;
    match need {
        N::Row { content } => format!("row:{content}"),
        N::Child { id } => format!("child:{id}"),
        N::Job { handle } => format!("job:{handle}"),
        N::Pid { pid, start } => format!("pid:{pid}:{start}"),
        N::Monitor { name } => format!("monitor:{name}"),
        N::Room { item, .. } => format!("room:{item}"),
        N::Operator { question, .. } => format!("operator:{question}"),
        N::External { what, .. } => format!("external:{what}"),
        N::Todo { seat, content } => format!("todo:{seat}:{content}"),
        N::Queue { id } => format!("queue:{id}"),
        N::Placement { id, .. } => format!("placement:{id}"),
        N::Answered { question, .. } => format!("answered:{question}"),
        N::Ask { ask, of, .. } => format!("ask:{ask}:{of}"),
        N::Owed { ask } => format!("owed:{ask}"),
        N::Unknown => "unknown".to_string(),
    }
}

/// What the queue has to say to the idle check, as of one arming - the second subject this
/// clock speaks about besides the plan, from the operator's report of eight merge-queue
/// rows stuck for hours with no sentence anywhere giving the TOTAL or the AGE.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueNews {
    /// There are rows stuck long enough that the count and the age are news.
    pub says: bool,
    /// How long until there are - the deadline a clock arms for when rows are stuck but too
    /// young. The crossing is not an event anything rings, so without this the census would wait for
    /// a turn a quiet session may never take.
    pub matures_in: Option<Duration>,
}

impl QueueNews {
    /// Nothing stuck, or nothing this session is the project of.
    pub fn none() -> Self {
        Self::default()
    }
}

/// One session's idle clock: the plan's deadline, the queue's deadline, and the ladder that
/// paces the plan's repeats. A session the daemon holds runs its clock in its own sessions table;
/// the bridge's seat runs one over its board and its packages.
pub struct TodoNagClock {
    /// How long after the last turn or board move the check comes due.
    window: Duration,
    /// The ceiling the repeated check retreats to - [`NAG_REPEAT_CAP`] unless `leticode.toml`'s
    /// `[nag] repeat_cap_seconds` said otherwise, on `window`'s own rule one gate down.
    cap: Duration,
    /// The shortest re-arm an operator add earns - [`OPERATOR_ADD_NAG_AFTER`], or the file's
    /// `[nag] floor_seconds`. A person who has just added a row is not reading anything.
    floor: Duration,
    /// When the check comes due, or `None` for a session with nothing to check - which is
    /// the common case, and the one that keeps the waiter's sleep unbounded (the worker's
    /// `next_nag_at` returns NIL; a child's `take_own_work_until` gets `None`).
    due: Option<Instant>,
    /// The plan notice `due` was armed for. A re-arm for the same notice keeps the deadline it
    /// has: a session woken every few minutes by a monitor re-armed it from each turn's end,
    /// so a thirty-minute floor never arrived and the check went silent for hours.
    armed_for: Option<String>,
    /// The plan notice last nagged with, whose repeats the backoff counts: a new notice starts at
    /// the base window, the same one repeats at [`Self::interval`]. A session keys it by sentence,
    /// a seat by [`the_plan_as_a_key`] of the rows ([`Self::keyed_by_plan`]).
    nagged: Option<String>,
    /// When `nagged` was sent - the anchor the repeat's interval is measured from. Written and
    /// cleared with `nagged`, so the two cannot disagree about whether a notice is outstanding.
    nagged_at: Option<Instant>,
    /// How many times in a row that same notice has been delivered - the backoff's exponent
    /// one-based: the first delivery is what makes the next gap twice the window. A different
    /// notice, and the operator speaking (which clears the notice), start the ladder over.
    repeats: u32,
    /// Whether the operator has paused this session's checks (`/nag pause`), handed in by
    /// whoever owns the clock from the harness it reads the board from ([`Self::hold`]) - the
    /// pause is the session's fact, on its config and its row, and the clock holds only a copy
    hold: NagHold,
    /// The queue's census, as of this arming - [`QueueNews`], handed in by [`Self::queue`] by
    /// the same owner that hands in `hold`, and for the same reason.
    queue: QueueNews,
    /// How long between two deliveries of the census - [`STUCK_REPEAT`] in every daemon, and a
    /// field for `window`'s reason exactly: a test that waited two hours would not be a test. See
    /// [`Self::set_repeat`], and `[queue] stuck_repeat_seconds` for the key that sets it.
    repeat: Duration,
    /// When the census is next due, or `None` when nothing is stuck - a deadline of its own
    /// beside the plan's. A notice whose text carries a GROWING NUMBER cannot be paced by
    /// comparing texts (it would be new at every delivery) nor by the plan's ladder
    census_due: Option<Instant>,
    /// When the census was last delivered - the anchor its repeat is measured from.
    census_said_at: Option<Instant>,
    /// Whether what this clock remembers is the PLAN and not the sentence. True for the bridge's
    /// seat, whose notice names its packages' jobs: a package starting or ending one rewrote the
    /// sentence, and twenty of those in fifteen minutes were twenty checks of one unchanged plan.
    keyed_by_plan: bool,
}

/// Is the operator holding this session's plan-check, and until when - the clock's copy of
/// the session's `/nag pause`. `Paused { until: None }` arms nothing at all; `Paused {
/// until
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NagHold {
    #[default]
    Running,
    Paused {
        until: Option<Instant>,
    },
    /// The provider's own clock holds this session: a usage limit with a known reset. Nothing is
    /// armed, neither the plan-check nor the queue's census: both are turns, and the model just
    /// refused one. The park's own deadline brings the session back.
    Parked,
}

impl TodoNagClock {
    /// The production clock, with the default four numbers when `leticode.toml` has no `[nag]`.
    /// `pub` for `serve_child_under`'s signature, which a test drives. Callers want
    /// [`Self::with_timings`]; `with_window` is for tests.
    pub fn new() -> Self {
        Self::with_timings(NagTimings::default())
    }

    /// A clock on `leticode.toml`'s numbers: `[nag]` over [`NagTimings::default`], and the
    /// census's repeat from `[queue]`. See [`NagTimings`].
    pub fn with_timings(t: NagTimings) -> Self {
        TodoNagClock {
            window: t.window,
            cap: t.cap,
            floor: t.floor,
            due: None,
            armed_for: None,
            nagged: None,
            nagged_at: None,
            repeats: 0,
            hold: NagHold::Running,
            queue: QueueNews::none(),
            repeat: t.census_repeat,
            census_due: None,
            census_said_at: None,
            keyed_by_plan: false,
        }
    }

    /// Key this clock by its PLAN rather than its sentence - the bridge's seat, whose notice names
    /// its packages' jobs. A session keeps its sentence: its own jobs are its
    /// own work, and a notice that gains a job is a notice it has not read.
    pub fn keyed_by_plan(mut self) -> Self {
        self.keyed_by_plan = true;
        self
    }

    /// A clock with a different window - the tests' door, and only theirs: driving the
    /// schedule has to be possible without sleeping through the window it pins.
    pub fn with_window(window: Duration) -> Self {
        Self::with_timings(NagTimings {
            window,
            ..NagTimings::default()
        })
    }

    /// The numbers this clock runs on, as one value - what `Sessions` hands to a court, so a
    /// session's own thread keeps the four the daemon opened it with.
    pub fn timings(&self) -> NagTimings {
        NagTimings {
            window: self.window,
            floor: self.floor,
            cap: self.cap,
            census_repeat: self.repeat,
        }
    }

    /// The session's pause, as of this arming - set by the owner before every [`Self::rearm`]
    /// and [`Self::operator_added`], from the harness (`Harness::nag_hold`), so the clock
    /// cannot hold a pause the session no longer has. It arms nothing by itself
    pub fn hold(&mut self, hold: NagHold) {
        self.hold = hold;
    }

    /// What the queue has to say, as of this arming - [`QueueNews`], set by the owner before
    /// every [`Self::rearm`], exactly as [`Self::hold`] is. It arms nothing by itself; the next
    /// re-arm reads it and decides `census_due`.
    pub fn queue(&mut self, news: QueueNews) {
        self.queue = news;
    }

    /// The clock's own numbers, as the `nag_` input carries them: how long since the check was last
    /// delivered, how many repeats, and the two bounds a layer's `next_ms` is held to. The idle
    /// readings the daemon owns (`idle_ms`, `operator_added_ms`) are left at zero here.
    pub fn readings(&self, now: Instant) -> letibot_plugin::nag::Clock {
        let ms = |d: Duration| d.as_millis().min(u128::from(u64::MAX)) as u64;
        letibot_plugin::nag::Clock {
            since_last_ms: self
                .nagged_at
                .map(|at| ms(now.saturating_duration_since(at))),
            repeats: self.repeats,
            idle_ms: 0,
            operator_added_ms: None,
            floor_ms: ms(self.window),
            cap_ms: ms(self.cap),
        }
    }

    /// Arm the next check at an interval somebody else chose - the door a nag layer's `next_ms`
    /// goes through, with the CLAMP already applied by the clock's owner.
    pub fn arm_in(&mut self, after: Duration, now: Instant) {
        self.due = Some(now + after);
    }

    /// Start (or stand down) the check, as of `now` - the one body the daemon's idle arm and a
    /// bridge seat's watcher both drive, so the two owners cannot drift. Six answers: nothing to
    /// ask about (no deadline at all); the plan moved (one base window from `now`)
    pub fn rearm(
        &mut self,
        todos: &[TodoItem],
        now: Instant,
        children: &ChildSessions,
        jobs: &RunningJobs,
    ) {
        // A paused session arms nothing but the pause's end - the operator's `/nag pause`
        // ahead of every other answer: what the plan says is not asked about while they hold it.
        if let NagHold::Paused { until } = self.hold {
            self.due = until;
            self.arm_census(now);
            return;
        }
        if matches!(self.hold, NagHold::Parked) {
            self.due = None;
            self.census_due = None;
            return;
        }
        // One window for every free head, in progress or not: a row whose work is in flight says
        // so with a wait, which takes it off the check until the wait ends, and a row in progress
        // with none at a turn's end is a row the model forgot.
        let floor = self.window;
        let askable = the_plan_as_checked(todos, children, jobs);
        let text = unfinished_plan(&askable, todos, children, jobs);
        // A PARKED plan is said once and then left alone: the person's answer is what wakes the
        // session, so a ladder repeating "parked" is a reminder about a question already in front
        // of them. Its TEXT is the identity here, a seat's clock too, whose key moves with its
        // packages' jobs and would otherwise say the same parked line again for nothing.
        if super::parked_on_the_operator(todos, children, jobs).is_some() {
            let fresh = now + floor;
            let news = self.should_arm(&askable, text.as_deref());
            self.due = match (news, self.due) {
                (true, Some(d)) if self.armed_for == text => Some(d.min(fresh)),
                (true, _) => Some(fresh),
                (false, _) => None,
            };
            self.armed_for = text;
            self.arm_census(now);
            return;
        }
        // EVERY ROW WAITS ON SOMETHING THAT CANNOT BE MOVED HERE. The clock is then the re-ask
        // schedule, not the ladder: an `external` wait is asked about at each doubling instant, a
        // waited-on process on its poll, and otherwise nothing until a wait resolves. The ladder's
        // identity is a sentence, and one carrying a child's age is news every minute.
        if super::plan_is_all_waits(todos, children, jobs) {
            self.armed_for = None;
            self.due = when_an_external_wait_is_reasked(todos, jobs)
                .into_iter()
                .chain(super::when_a_wait_naming_nothing_is_reasked(
                    todos, todos, children, jobs,
                ))
                .chain(when_a_young_child_grows_up(todos, children))
                .chain(when_an_ending_is_digested(todos, jobs))
                .chain(when_a_queue_reviewer_goes_quiet(todos, children))
                .chain(when_a_waited_process_is_read_again(todos, jobs))
                .min()
                .map(|left| now + left);
            self.arm_census(now);
            return;
        }
        if self.should_arm(&askable, text.as_deref()) {
            let fresh = now + floor;
            self.due = match (self.due, &self.armed_for) {
                (Some(d), Some(was)) if Some(was) == text.as_ref() => Some(d.min(fresh)),
                _ => Some(fresh),
            };
            self.armed_for = text;
            self.arm_census(now);
            return;
        }
        self.armed_for = None;
        self.due = if unfinished_plan(
            &the_plan_as_checked(todos, children, jobs),
            todos,
            children,
            jobs,
        )
        .is_some()
        {
            // `nagged_at` is written and cleared with `nagged`, and this arm runs only with a
            // notice outstanding, so the anchor is there. An external wait lapsing sooner changes
            // the plan, so it is due then.
            let ladder = self.nagged_at.map(|at| at + self.interval().max(floor));
            let lapse = when_an_external_wait_is_reasked(todos, jobs)
                .into_iter()
                .chain(when_a_waited_process_is_read_again(todos, jobs))
                .min()
                .map(|left| now + left);
            ladder.into_iter().chain(lapse).min()
        } else {
            // The young child's deadline, or the end of an ending's grace, whichever is first. A grace
            // normally ends at a turn end, which re-arms this clock by itself; the deadline is for the
            // model that read the completion and went idle (see `when_an_ending_is_digested`).
            when_a_young_child_grows_up(todos, children)
                .into_iter()
                .chain(when_an_ending_is_digested(todos, jobs))
                .chain(when_a_queue_reviewer_goes_quiet(todos, children))
                .chain(when_an_external_wait_is_reasked(todos, jobs))
                .chain(when_a_waited_process_is_read_again(todos, jobs))
                .min()
                .map(|left| now + left)
        };
        self.arm_census(now);
    }

    /// Re-arm as if the owner had just gone quiet at `now`, for a seat where every tool call is a
    /// turn: an undelivered notice moves to `now`, since a seat calling tools has not stalled. A
    /// delivered notice waits out the ladder, so an unchanged board is said once.
    pub fn rearm_from(
        &mut self,
        todos: &[TodoItem],
        now: Instant,
        children: &ChildSessions,
        jobs: &RunningJobs,
    ) {
        self.armed_for = None;
        self.due = None;
        self.rearm(todos, now, children, jobs);
    }

    /// Whether this plan is new to this clock - [`nag_should_arm`] with the identity this clock
    /// keeps: a session's sentence, a seat's plan.
    fn should_arm(&self, askable: &[TodoItem], text: Option<&str>) -> bool {
        match text {
            None => false,
            Some(text) if !self.keyed_by_plan => self.nagged.as_deref() != Some(text),
            Some(_) => {
                let key = the_plan_as_a_key(askable);
                self.nagged.as_deref() != Some(key.as_str())
            }
        }
    }

    /// Arm the queue's census, as of `now` - the clock's second subject, on its own deadline. A
    /// pause arms nothing (a census is a nag)
    fn arm_census(&mut self, now: Instant) {
        // A queue with nothing stuck ENDS that census, so the next set of rows starts its own
        // clock: without this, the anchor of a census whose rows are gone would pace the first
        // notice of the next incident at up to one interval.
        if !self.queue.says && self.queue.matures_in.is_none() {
            self.census_said_at = None;
        }
        self.census_due = if matches!(self.hold, NagHold::Paused { .. }) {
            None
        } else if let Some(left) = self.queue.matures_in {
            Some(now + left)
        } else if let Some(at) = self.census_said_at {
            self.queue.says.then(|| at + self.repeat)
        } else if self.queue.says {
            Some(now)
        } else {
            None
        };
    }

    /// Whether the census is due as of `now`, spending the deadline when it is - `due_now`'s
    /// shape and its reason: the disarm is before the work, so a delivery that took longer than
    /// the interval does not fire again at once.
    pub fn census_due_now(&mut self, now: Instant) -> bool {
        match self.census_due {
            Some(at) if at <= now => {
                self.census_due = None;
                true
            }
            _ => false,
        }
    }

    /// Record that the census was delivered, as of `now` - before the outcome is known, for
    /// `said`'s reason: a notice whose write failed still counts as said, or it would come back at
    /// every pass. The repeat is anchored here and nowhere else.
    pub fn census_said(&mut self, now: Instant) {
        self.census_said_at = Some(now);
        self.census_due = self.queue.says.then(|| now + self.repeat);
    }

    /// When the census is next due, for the waiter's deadline.
    pub fn census_due_at(&self) -> Option<Instant> {
        self.census_due
    }

    /// How long after the last delivery the same notice may be sent again - the base window
    /// doubled once per delivery, capped at [`Self::cap`] because a reminder that has retreated
    /// into an hour is a plan that can stall unnoticed for an afternoon.
    fn interval(&self) -> Duration {
        let mut interval = self.window;
        for _ in 0..self.repeats {
            interval = (interval * 2).min(self.cap);
        }
        interval
    }

    /// The operator has spoken: a new idle period, and the check may be made again. Whatever
    /// they said may have changed what the plan should be, so the once-per-saying is earned
    /// back. And the backoff goes with the notice
    pub fn prompt_arrived(&mut self) {
        self.armed_for = None;
        self.due = None;
        self.nagged = None;
        self.nagged_at = None;
        self.repeats = 0;
    }

    /// The operator ADDED a row to the board
    pub fn operator_added(
        &mut self,
        todos: &[TodoItem],
        now: Instant,
        children: &ChildSessions,
        jobs: &RunningJobs,
    ) {
        self.prompt_arrived();
        self.rearm(todos, now, children, jobs);
        // And not while the operator has paused the checks - the sooner check their row
        // earns is still a check, and `/nag pause` says so in its reply.
        if matches!(self.hold, NagHold::Paused { .. }) {
            return;
        }
        if nag_should_arm(todos, None, children, jobs) {
            self.due = Some(now + self.window.min(self.floor));
        }
    }

    /// Record the notice a delivery just sent, as of `now` - before the outcome is known, which
    /// is deliberate: a check whose turn failed still counts as said, or the same notice would
    /// come back every window, which is the metronome at a slower rate.
    pub fn said(&mut self, notice: Option<String>, now: Instant) {
        self.record(notice, now);
    }

    /// [`Self::said`] for a clock keyed by its plan: what is recorded is the plan this notice asked
    /// about, so the delivery of the same plan is a repeat whatever the packages did meanwhile.
    pub fn said_plan(&mut self, rows: &[TodoItem], notice: Option<String>, now: Instant) {
        let key = notice.as_ref().map(|_| the_plan_as_a_key(rows));
        self.record(key, now);
    }

    /// Whether `rows` is the plan this clock ALREADY said, at a ladder step it has not reached: a
    /// seat's pass that finds one delivers nothing. The plan key holds no ages, while the notice is
    /// full of them and the seat's clock is armed at the re-ask instant of every wait on its board,
    /// so one unchanged plan came back nine times in nine minutes over fourteen rows that had not
    /// moved (measured live, 12-31). Only the ladder says an unchanged plan, and it doubles per
    /// DELIVERY - which is why a pass held here must not reach [`Self::said_plan`].
    pub fn said_this_plan_already(&self, rows: &[TodoItem], now: Instant) -> bool {
        let key = the_plan_as_a_key(rows);
        self.nagged.as_deref() == Some(key.as_str())
            && self
                .nagged_at
                .is_none_or(|at| now < at + self.interval().max(self.window))
    }

    /// The one place a delivery is remembered: its identity, the ladder's step, and the anchor.
    fn record(&mut self, identity: Option<String>, now: Instant) {
        self.repeats = match (&self.nagged, &identity) {
            (Some(was), Some(is)) if was == is => self.repeats.saturating_add(1),
            _ => 1,
        };
        self.nagged = identity;
        self.nagged_at = Some(now);
        self.armed_for = None;
    }

    /// The deadline for whoever waits on this clock: the worker for a session it holds, a child's
    /// serving thread, or a seat's watcher. `None` when nothing is armed, so nothing spins.
    pub fn due_at(&self) -> Option<Instant> {
        self.due
    }

    /// Whether the check is due as of `now`, spending the deadline when it is. The disarm is
    /// before the turn that answers it: a delivery that left the old deadline in place would
    /// fire again immediately. And a session that is NOT due keeps its deadline.
    pub fn due_now(&mut self, now: Instant) -> bool {
        match self.due {
            Some(at) if at <= now => {
                self.due = None;
                true
            }
            _ => false,
        }
    }

    /// Change the window of a clock that already exists - the door `Sessions::set_nag_window`
    /// goes through, for a test that must drive a delivery on a session `open_first` already
    /// armed at the production window. The deadline already armed is left alone
    pub fn set_window(&mut self, window: Duration) {
        self.window = window;
    }

    /// Change the census's repeat on a clock that already exists - [`Self::set_window`]'s twin
    /// and `Sessions::set_stuck_repeat` is its only caller. The deadline already armed is left
    /// alone; the next arming and the next delivery read the new repeat.
    pub fn set_repeat(&mut self, repeat: Duration) {
        self.repeat = repeat;
    }

    /// The deadline arrived and is being answered - `serve_child`'s half of the
    /// disarm `due_now` performs for the worker, which learns the same fact from
    /// `OwnWork::TimedOut` instead.
    pub fn fired(&mut self) {
        self.due = None;
    }
}

impl Default for TodoNagClock {
    fn default() -> Self {
        Self::new()
    }
}
