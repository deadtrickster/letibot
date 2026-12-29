//! `job_list`, `job_output`, `job_wait`, `job_kill`: background job control where every
//! predicate is a handle, so no wait or kill can match its own waiter, and where three
//! outcomes stay distinct - it happened, the deadline passed, it was never there.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use letibot_transcript::text::clip_chars;
use serde_json::Value;

use crate::backend::ExecBackend;
use crate::exec::{Firing, JobId, JobView, Monitor, ProcessHost, ScopeId, ScopeKind, Waited};
use crate::runtime::{Actor, Invocation, InvokeCtx, Tool};
use crate::schema::{Access, ToolSchema};

/// Bytes `job_output` returns by default. It is the recovery path for a capped
/// `bash`, so this is generous - and it is excluded from the spill budget by name
/// ([`crate::exec::exec_budget`]) for the same reason.
const DEFAULT_OUTPUT_BYTES: usize = 60_000;
/// The longest a wait may be asked for. Past this the honest thing is to let the
/// turn end and look again.
const MAX_WAIT_MS: u64 = 900_000;
const DEFAULT_WAIT_MS: u64 = 60_000;
/// The longest `job_output` will hold its own call open for bytes that have not arrived. Long
/// enough for a server's first line or a compiler's first warning; short enough that a model
/// which waited the whole of it still has the turn left to act in. A wait for a job's ENDING is
/// `job_wait`'s business and goes to [`MAX_WAIT_MS`]; this one waits for its first words.
const MAX_OUTPUT_WAIT_SECS: u64 = 60;
/// The wait `job_output` suggests to a reader that asked for none. Shorter than the cap: the
/// first suggestion should be the smallest wait that usually answers the question. Named by the
/// gate's own-job-poll refusal as well, so the verb and the refusal spell one call.
pub(crate) const SUGGESTED_OUTPUT_WAIT_SECS: u64 = 30;

/// What a wait says when the host answered none of its status queries about the job. The progress
/// check reads it (`ProgressDetector::observe`): such a result says nothing about the work, so the
/// round it was in is neither progress nor a stalled one.
pub const UNANSWERED_STATUS: &str = "no status query about it was answered during this wait";

/// Did a tool result come from a status query that timed out, and nothing else? Read off the
/// payload, which is where the wait says it, so a detector needs no second channel into the job.
pub fn status_went_unanswered(payload: &str) -> bool {
    payload.contains(UNANSWERED_STATUS)
}

fn no_process_host(ctx: &InvokeCtx<'_>) -> Invocation {
    Invocation::failed(
        "this session's backend cannot start processes, so it has no jobs",
        format!(
            "the backend is `{}`. This is not a claim that there are no jobs — there \
             is no job table to look in. A session that runs commands is opened with \
             `HostBackend::executable`.",
            ctx.backend.describe()
        ),
    )
}

/// Clause 1 for a job id that is not there: the list, and the nearest name in it.
/// The table is the one the name was matched against, so the answer cannot drift from it.
pub(crate) fn unknown_job(jobs: &[JobView], asked: &str) -> Invocation {
    let mut body = if jobs.is_empty() {
        // A denominator of zero. `no such job` over an empty table and `no such
        // job` over a table of twelve are different facts.
        "this session has started 0 jobs, so there is nothing to look in. Start one \
         with `bash`."
            .to_string()
    } else {
        let mut s = format!("this session has {}:\n", counted(jobs.len(), "job", "jobs"));
        for j in jobs {
            s.push_str(&format!(
                "  {} — {} — {}\n",
                j.label(),
                j.state.word(),
                clip(&j.command, 80)
            ));
        }
        s
    };
    // Both handles, because both are accepted. A model that wrote a name it nearly
    // remembered should be told the name, and a model that wrote an id should be told the
    // id; the nearest is the nearest of either.
    let names: Vec<String> = jobs
        .iter()
        .flat_map(|j| [j.id.0.clone(), j.slug.clone().unwrap_or_default()])
        .filter(|n| !n.is_empty())
        .collect();
    if let Some(n) = nearest(asked, &names) {
        body.push_str(&format!("\nthe nearest to `{asked}` is `{n}`.\n"));
    }
    Invocation::failed(format!("no job called `{asked}`"), body)
}

/// Which job the caller meant, over the daemon's table rather than over the host.
/// The id wins, and a name that fits more than one job is not a name.
enum Picked {
    /// Exactly one job, by its index in the table: the id the caller wrote, or the one job
    /// carrying that name.
    One(usize),
    /// Nothing in the table has that id and nothing carries that name.
    Unknown,
    /// The name fits more than one job, so it does not identify one.
    Ambiguous(Vec<JobId>),
}

fn pick_job(jobs: &[JobView], asked: &str) -> Picked {
    // An empty argument is not a name and not an id: the caller asked for nothing.
    if asked.trim().is_empty() {
        return Picked::Unknown;
    }
    // The id first, and it always wins. It is the handle the daemon mints, and a job
    // whose *name* happens to be another job's id must not steal the call.
    if let Some(i) = jobs.iter().position(|j| j.id.0 == asked) {
        return Picked::One(i);
    }
    let named: Vec<JobId> = jobs
        .iter()
        .filter(|j| j.slug.as_deref() == Some(asked))
        .map(|j| j.id.clone())
        .collect();
    match named.len() {
        0 => Picked::Unknown,
        1 => Picked::One(
            jobs.iter()
                .position(|j| j.id == named[0])
                .expect("the id came from this table"),
        ),
        _ => Picked::Ambiguous(named),
    }
}

/// A job, from what the caller wrote: the id the daemon mints, or the name the agent
/// stated when it backgrounded it. Exact, never fuzzy; a near miss is only named in the refusal.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
fn resolve_job(host: &dyn ProcessHost, asked: &str) -> Result<JobView, Invocation> {
    resolve_job_in(&host.jobs(), asked)
}

/// [`resolve_job`] over a table already in hand - the one rule, for a caller that is not a job
/// tool: `todo_write`'s `wait_on` names a job the same way `job_output` does, and a second
/// spelling of *which job did the caller mean* would be the one that disagreed.
#[allow(clippy::result_large_err)] // Invocation is the failed row the caller shows; boxing it reshapes the tool API
pub(crate) fn resolve_job_in(jobs: &[JobView], asked: &str) -> Result<JobView, Invocation> {
    match pick_job(jobs, asked) {
        Picked::One(i) => Ok(jobs[i].clone()),
        Picked::Unknown => Err(unknown_job(jobs, asked)),
        Picked::Ambiguous(ids) => Err(ambiguous_job(jobs, asked, &ids)),
    }
}

/// Whether `asked` names a job in this session's own table - the id the daemon minted, the name
/// the agent stated, or a name two of its jobs answer to - and none of them is the operator's own
/// run. [`Picked::Unknown`] is the one answer that is not the session's: nothing it started is
/// called that, so whatever the caller meant, it was not started here.
fn owns_the_job(host: &dyn ProcessHost, asked: &str) -> bool {
    let jobs = host.jobs();
    match pick_job(&jobs, asked) {
        // A name two jobs answer to is refused by the tool, and is still about the session's own.
        Picked::One(i) => !host.is_the_operators_run(&jobs[i].id),
        Picked::Ambiguous(ids) => ids.iter().all(|id| !host.is_the_operators_run(id)),
        Picked::Unknown => false,
    }
}

/// `job_extend` and `job_resume`: one `job` argument, and it is the session's own or the call is
/// anybody's.
fn owns_a_job(backend: &dyn ExecBackend, args: &Value) -> bool {
    let Some(host) = backend.processes() else {
        return false;
    };
    args.get("job")
        .and_then(Value::as_str)
        .is_some_and(|asked| owns_the_job(host, asked))
}

/// Whether `name` is a scope this session has open and no run a person is answering is in it:
/// the turn scope is shared with the operator's own console, so ending it is theirs to be asked
/// about while their run is in it.
fn owns_the_scope(host: &dyn ProcessHost, name: &str) -> bool {
    let Some(scope) = resolve_scope(host, name) else {
        return false;
    };
    host.jobs()
        .iter()
        .filter(|j| j.state.is_running())
        // The predicate `end_scope` kills by: a job's own cgroup sits under its owner's.
        .filter(|j| j.scope.path.starts_with(&scope.path))
        .all(|j| !host.is_the_operators_run(&j.id))
}

/// A job a [`JobTable`] resolved: the handle a row stores, and what the table knew of it.
pub struct Found {
    /// The handle the daemon minted, which is what `RunningJobs` and `job_fate` are asked about.
    pub handle: String,
    /// Whether it still runs. A `job` wait on one that has ended is refused, not armed.
    pub running: bool,
    /// The listing's word for it, for the refusal that says it is over.
    pub word: String,
}

/// Why a table could not say which job was meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobLookup {
    /// Nothing in the table has that id and nothing carries that name.
    Unknown,
    /// `n` jobs answer to that name, so it names none of them.
    Several(usize),
}

/// A job table a board's `job` waits are resolved against. Both the daemon and a Claude Code
/// seat write boards, and the refusals are built from these questions so the words read the same
/// whoever answers.
pub trait JobTable {
    /// The one job `asked` names, by the id the daemon mints or the name it was started under.
    fn look(&self, asked: &str) -> Result<Found, JobLookup>;
    /// Whether `name` is a handle or a name this table knows at all, running or ended: a `job` need
    /// naming one stays a job need and is not read as a child.
    fn knows(&self, name: &str) -> bool;
    /// The refusal for a name nothing here holds, in this table's own words - its listing is the
    /// useful half, and only the table can write it.
    fn unknown(&self, asked: &str) -> Invocation;
    /// The refusal for a name more than one job answers to.
    fn several(&self, asked: &str) -> Invocation;

    /// The background tasks of a SEAT's own tool this table also resolves: a seat's board has them,
    /// a daemon's job table has not. The three doors below are built on it, so a table hands the
    /// record over or keeps all three defaults.
    fn seat_tasks(&self) -> Option<&Mutex<SeatTasks>> {
        None
    }

    /// Whether `todo_write`'s `task_done` is this table's to take: it names a task of a seat's own
    /// tool, and nothing else can report one.
    fn holds_seat_tasks(&self) -> bool {
        self.seat_tasks().is_some()
    }

    /// Record `id` as a task the seat says is running - called for an id [`seat_task_shaped`] that
    /// [`Self::look`] did not hold; `false` for a table that is not a seat's, and the wait refuses.
    /// A call refused further on leaves it open: nothing waits on it, and the seat did say so.
    fn open_task(&self, id: &str) -> bool {
        let Some(tasks) = self.seat_tasks() else {
            return false;
        };
        tasks.lock().unwrap_or_else(|e| e.into_inner()).open(id);
        true
    }

    /// Record each id as ended by the seat's word, and say which were open here.
    fn end_tasks(&self, ids: &[String]) -> Vec<TaskEnd> {
        self.seat_tasks()
            .map(|tasks| tasks.lock().unwrap_or_else(|e| e.into_inner()).end(ids))
            .unwrap_or_default()
    }
}

impl JobTable for [JobView] {
    fn look(&self, asked: &str) -> Result<Found, JobLookup> {
        match pick_job(self, asked) {
            Picked::One(i) => Ok(Found {
                handle: self[i].id.0.clone(),
                running: self[i].state.is_running(),
                word: self[i].state.word(),
            }),
            Picked::Unknown => Err(JobLookup::Unknown),
            Picked::Ambiguous(ids) => Err(JobLookup::Several(ids.len())),
        }
    }

    fn knows(&self, name: &str) -> bool {
        self.iter()
            .any(|j| j.id.0 == name || j.slug.as_deref() == Some(name))
    }

    fn unknown(&self, asked: &str) -> Invocation {
        unknown_job(self, asked)
    }

    fn several(&self, asked: &str) -> Invocation {
        match pick_job(self, asked) {
            Picked::Ambiguous(ids) => ambiguous_job(self, asked, &ids),
            // `several` is only asked after `look` said so, and the table cannot change between.
            _ => unknown_job(self, asked),
        }
    }
}

/// The same table as a `Vec` - and the impl that makes a caller's `Some(&host.jobs())` compile: a
/// `&[JobView]` is itself a fat pointer, so it cannot unsize into `&dyn JobTable`, and a `&Vec`
/// can.
impl JobTable for Vec<JobView> {
    fn look(&self, asked: &str) -> Result<Found, JobLookup> {
        self.as_slice().look(asked)
    }

    fn knows(&self, name: &str) -> bool {
        self.as_slice().knows(name)
    }

    fn unknown(&self, asked: &str) -> Invocation {
        self.as_slice().unknown(asked)
    }

    fn several(&self, asked: &str) -> Invocation {
        self.as_slice().several(asked)
    }
}

/// The background tasks of a SEAT's own tool that its rows wait on, by the seat's word alone: a
/// Claude Code session's `b…` and `k…`, which nothing here can see end. Open from the call that
/// attaches a wait on one, ended by the call that reports it; kept for the bridge process's life.
#[derive(Debug, Default)]
pub struct SeatTasks {
    open: BTreeSet<String>,
    ended: BTreeSet<String>,
}

impl SeatTasks {
    /// Record `id` as a task the seat says is running. Only reached for an id the record does not
    /// know: an ended one is refused as over before the caller gets here, so an id is open, ended
    /// or unnamed and never two of those.
    pub fn open(&mut self, id: &str) {
        self.open.insert(id.to_string());
    }

    /// Record each of `ids` as ended by the seat's word, and say for each whether it was open here
    /// - whether any row could have been waiting on it.
    pub fn end(&mut self, ids: &[String]) -> Vec<TaskEnd> {
        ids.iter()
            .map(|id| {
                let was_open = self.open.remove(id);
                self.ended.insert(id.clone());
                TaskEnd {
                    id: id.clone(),
                    was_open,
                }
            })
            .collect()
    }

    /// What the table knows of `id`: open is running, ended is a wait refused as over, and `None`
    /// is an id the seat has not named.
    pub fn found(&self, id: &str) -> Option<Found> {
        if self.open.contains(id) {
            Some(Found {
                handle: id.to_string(),
                running: true,
                word: "running".into(),
            })
        } else if self.ended.contains(id) {
            Some(Found {
                handle: id.to_string(),
                running: false,
                word: TASK_ENDED_WORD.to_string(),
            })
        } else {
            None
        }
    }

    /// Whether `id` is one the seat has named, open or ended.
    pub fn knows(&self, id: &str) -> bool {
        self.open.contains(id) || self.ended.contains(id)
    }

    /// The tasks the seat has not reported ended, in id order: what the plan check reads as running.
    pub fn open_ids(&self) -> impl Iterator<Item = &str> {
        self.open.iter().map(String::as_str)
    }
}

/// The listing's word for a task the seat reported done, in the refusal that says a wait on it is
/// over.
pub const TASK_ENDED_WORD: &str = "you reported it done";

/// What [`JobTable::end_tasks`] found for one id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEnd {
    pub id: String,
    /// Whether the table held it open - so whether any row could have been waiting on it. An id the
    /// seat never named is recorded as ended all the same: it is the seat's word, and a later wait on
    /// it is refused as over.
    pub was_open: bool,
}

/// Whether `id` is shaped like a background task of a Claude Code SEAT's own tool: `b…` or `k…`,
/// then lowercase letters, digits, `-` or `_`, with a digit among them. The digit keeps a WORD out
/// (`build` is a job's name, not an id); the shape is disjoint from every handle a daemon mints.
pub fn seat_task_shaped(id: &str) -> bool {
    let Some(rest) = id.strip_prefix(['b', 'k']) else {
        return false;
    };
    !rest.is_empty()
        && rest.bytes().any(|b| b.is_ascii_digit())
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// The task-id shape in words, for every refusal that names it: [`seat_task_shaped`].
pub const TASK_ID_SHAPE: &str =
    "`b…` or `k…`, then letters, digits, `-` or `_`, and a digit among them — a word is not an id";

/// The refusal for a name that fits more than one job: guessing would act on a job the
/// caller did not name, so both ids are listed and the name is kept as it was asked for.
fn ambiguous_job(jobs: &[JobView], asked: &str, ids: &[JobId]) -> Invocation {
    let lines: String = ids
        .iter()
        .filter_map(|id| jobs.iter().find(|j| &j.id == id))
        .map(|j| {
            format!(
                "  {} — {} — {}\n",
                j.label(),
                j.state.word(),
                clip(&j.command, 80)
            )
        })
        .collect();
    Invocation::failed(
        format!(
            "`{asked}` is the name of {} jobs, so it does not name one",
            ids.len()
        ),
        format!(
            "{lines}\nNothing was done. Use the id — the name was meant to save looking it \
             up, and a name that fits two jobs cannot do that.\n"
        ),
    )
}

/// A command on ONE line, cut to `n` characters. The cap is the caller's, and each has its own.
fn clip(s: &str, n: usize) -> String {
    clip_chars(&s.replace('\n', " "), n)
}

fn nearest(want: &str, have: &[String]) -> Option<String> {
    have.iter()
        .map(|h| (super::edit_distance(want, h), h))
        .filter(|(d, h)| *d <= h.len().max(want.len()) / 2)
        .min_by_key(|(d, _)| *d)
        .map(|(_, h)| h.clone())
}

fn secs(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{}.{}s", s, d.subsec_millis() / 100)
    } else {
        format!("{}m{:02}s", s / 60, s % 60)
    }
}

// ---------------------------------------------------------------- job_list

// -------------------------------------------------------------- job_list

/// The two lines a `job_list` opens with: the denominator, and where the rest went when
/// nothing is running. Pure so the wording is assertable without a host or a cgroup tree.
///
/// `child_rows` means the listing carries a RUNNING child's open work, so the opening must not
/// say `Nothing is running` about a tree that is.
fn job_list_summary(
    want: Option<&str>,
    everything: bool,
    total: usize,
    in_scope: usize,
    running: usize,
    child_rows: bool,
) -> String {
    let settled = in_scope - running;
    let jobs = counted(total, "job", "jobs");
    // Nothing of THIS session's own, but not nothing at all: say which of the two it is.
    if running == 0 && child_rows {
        return format!(
            "Nothing of your own is running{}; your RUNNING children hold open work, listed under \
             their own name below.\n",
            if settled > 0 {
                format!(
                    ", and {} {} settled",
                    counted(settled, "job", "jobs"),
                    have(settled)
                )
            } else {
                String::new()
            },
        );
    }
    // Nothing running is the answer, so it goes first; the settled count inside it says
    // where the rest went, rather than being said again on the line below.
    if running == 0 && settled > 0 {
        return match want {
            Some(w) => format!(
                "Nothing is running in scope `{w}`; {} there {} settled — \
                 `job_list` with `all: true` shows them.\n",
                counted(settled, "job", "jobs"),
                have(settled)
            ),
            None => format!(
                "Nothing is running; {} {} settled — `job_list` with \
                 `all: true` shows every one.\n",
                counted(settled, "job", "jobs"),
                have(settled)
            ),
        };
    }
    match (want, everything) {
        (Some(w), true) => {
            format!("{in_scope} of {jobs} this session started are in scope `{w}`.\n")
        }
        (Some(w), false) => format!(
            "{running} of {jobs} this session started are still running in scope `{w}`; \
             {} there are not listed — `job_list` with `all: true` shows \
             them.\n",
            counted(settled, "settled job", "settled jobs")
        ),
        (None, true) => format!("{jobs} this session has started.\n"),
        (None, false) => format!(
            "{running} of {jobs} this session has started are still running; {} settled \
             and not listed — `job_list` with `all: true` shows every one.\n",
            counted(settled, "job", "jobs")
        ),
    }
}

/// One job's row: the handle, the state, and every fact that tells a job that is working from a
/// stale handle. Pure, so the words about a job's cgroup can be asserted against a fake cgroup
/// tree without a host - which is the whole point of a listing.
#[cfg(test)]
fn job_row(j: &JobView) -> String {
    job_row_said(j, &mut std::collections::HashSet::new(), None)
}

/// A cgroup's pids are the host's, and the model's shell has its own PID namespace: a `ps` from
/// inside the sandbox answers about other processes, so a pid it cannot find is not a job that ended.
const PID_CAVEAT: &str = "\nA pid above is a host pid, which your shell cannot see (it has its own \
     PID namespace): `ps` and `kill` prove nothing about these jobs. Use `job_kill`.\n";

/// `child` tags the row as one of the session's RUNNING children's, named the way the parent calls
/// that child. A parent that reads one listing must not take a child's job for its own — the handle
/// is the child's, and `job_kill` would refuse it — so the tag is on the row rather than in a header
/// a reader may have scrolled past. `None` is this session's own job, which is every row this
/// function built before there were child rows.
fn job_row_said(
    j: &JobView,
    said: &mut std::collections::HashSet<String>,
    child: Option<&str>,
) -> String {
    let running = j.state.is_running();
    let mut s = format!(
        "\n{}  [{}]\n  command: {}\n  scope:   {} — {}\n",
        // The name beside the id, as everywhere ([`JobView::label`]): the listing is
        // where a model finds the handle, and the name it stated is a handle now.
        j.label(),
        j.state_phrase(),
        clip(&j.command, 160),
        j.owner,
        j.owner.kind.reaped_when(),
    );
    if let Some(c) = child {
        s.push_str(&format!("  child:   {c}\n"));
    }
    if running {
        s.push_str(&format!("  pid:     {} — a host pid\n", j.pid));
    } else {
        s.push_str(&format!("  pid:     {}\n", j.pid));
    }
    s.push_str(&format!(
        "  elapsed: {}\n  output:  {} bytes{}\n",
        secs(j.elapsed),
        j.produced,
        match j.since_last_output {
            // Work done, and when it last moved. Not "alive".
            Some(d) => format!(", last wrote {} ago", secs(d)),
            None => ", nothing written yet".to_string(),
        },
    ));
    // Where the whole of it is, on every row that has somewhere: the window's
    // byte count alone would be the one place that did not name the file.
    if let Some(f) = &j.output_file {
        s.push_str(&format!("  file:    {} (from byte {})\n", f.path, f.from));
    }
    // What the shell inside this job said about the lines it ran, out of its own OSC 133 marks.
    // Said only where the stream said it: an unmarked job gets no line rather than a line of
    // zeros, because *nothing marked anything* and *everything passed* are different facts.
    if !j.marks.is_empty() {
        s.push_str(&format!("  marks:   {}\n", mark_rows(&j.marks)));
    }
    s.push_str(&live_lines_said(j, said));
    s
}

/// The commands a job's marks close, as one clause: how many, then the last few with the answer
/// each one gave and how long its output was open. The last few because an interactive shell
/// marks every line it ever ran and a listing has one row's room; the tail is where "what did it
/// just do" is answered. No command text: a mark says a line ended and how it ended, never what
/// the line was.
fn mark_rows(marks: &[crate::exec::marks::Command]) -> String {
    const SHOW: usize = 4;
    let earlier = marks.len().saturating_sub(SHOW);
    let shown: Vec<String> = marks[earlier..]
        .iter()
        .map(|m| match (m.exit, m.ran) {
            (Some(code), Some(d)) => format!("exit {code} in {}", secs(d)),
            (Some(code), None) => format!("exit {code}"),
            (None, Some(d)) => format!("ended in {}", secs(d)),
            (None, None) => "ended".to_string(),
        })
        .collect();
    let tail = if earlier > 0 {
        format!(", +{earlier} earlier")
    } else {
        String::new()
    };
    format!(
        "{} {} marked: {}{tail}",
        marks.len(),
        if marks.len() == 1 {
            "command"
        } else {
            "commands"
        },
        shown.join(", "),
    )
}

/// What a running job's cgroup says about it, as the lines every result about it carries: its
/// listing's, `job_output`'s and `job_wait`'s alike, because the question is one question - is
/// this job doing anything, or is it a handle whose process is gone.
fn live_lines(j: &JobView) -> String {
    live_lines_said(j, &mut std::collections::HashSet::new())
}

fn live_lines_said(j: &JobView, said: &mut std::collections::HashSet<String>) -> String {
    let mut s = String::new();
    if let Some(h) = &j.holding {
        s.push_str(&format!("  cgroup:  {}\n", h.processes_clause()));
    }
    if let Some(cpu) = j.holding.as_ref().and_then(|h| h.cpu) {
        s.push_str(&format!("  cpu:     {}\n", cpu.clause()));
    }
    match j.holding.as_ref().and_then(|h| h.io_clause()) {
        Some(io) => s.push_str(&format!("  io:      {io}\n")),
        // An ended job keeps its total: what it wrote is the question a full disk asks.
        None if !j.state.is_running() => {
            if let Some(u) = j.io.filter(|u| u.stat.wbytes > 0) {
                s.push_str(&format!("  io:      {}\n", u.clause(None)));
            }
        }
        None => {}
    }
    for mark in [&j.io_marks.frozen, &j.io_marks.throttled]
        .into_iter()
        .flatten()
    {
        s.push_str(&format!("  io:      {mark}\n"));
    }
    if let Some(m) = j.memory_clause() {
        match said.insert(m.clone()) {
            true => s.push_str(&format!("  memory:  {m}\n")),
            false => s.push_str("  memory:  as the row above says\n"),
        }
    }
    // Last, because it is about the two lines above: silence is only a warning beside a count
    // of processes and a CPU figure that say whether the work is moving.
    if let Some(w) = j.silence_warning() {
        s.push_str(&format!("  warning: {w}\n"));
    }
    s
}

/// How many of one child's rows one listing shows. The child's own history is its own to read; the
/// parent is being told what its children are holding, and forty of a child's finished `grep`s would
/// bury the parent's own rows, which is the defect this tool already refuses for one session.
const CHILD_ROWS_SHOWN: usize = 20;

/// The line above a RUNNING children's rows: what the section is, and the two things a reader must
/// not infer from it — that a child's handle is the parent's to end, and that a child with no row
/// here has done nothing.
const CHILDREN_LEAD: &str = "\nyour RUNNING children hold work of their own, listed under their own \
     name. A child's handle is NOT yours to `job_kill` — it belongs to the child's session — and its \
     finished one-shot commands are not listed here: ask the child, or read its session's `job_list`.\n";

/// One RUNNING child's part of the parent's listing: a header naming the child and counting what it
/// holds, then its rows, each tagged. Empty when it holds nothing this listing shows, so a parent of
/// three idle children gets its own answer and no section.
///
/// The rule is the tool's own rule applied to the child: open work always, backgrounded work only
/// under `all`, and a finished one-shot command never — a parent asking what its children are HOLDING
/// is not asking for their history.
fn child_listing(
    label: &str,
    jobs: Vec<JobView>,
    monitors: Option<(Vec<std::sync::Arc<Monitor>>, Vec<Firing>)>,
    everything: bool,
    said: &mut std::collections::HashSet<String>,
) -> String {
    let shown: Vec<_> = jobs
        .iter()
        .filter(|j| j.state.is_running() || (everything && j.background.is_some()))
        .collect();
    let live = monitors
        .as_ref()
        .map(|(m, _)| m.clone())
        .unwrap_or_default();
    let fired: Vec<Firing> = if everything {
        monitors
            .as_ref()
            .map(|(_, f)| f.clone())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if shown.is_empty() && live.is_empty() && fired.is_empty() {
        return String::new();
    }
    // The window says it is one: the child holds more than the listing shows, and the count is the
    // difference — never silence, which is what made the answer this replaces untrustworthy.
    let held = jobs
        .iter()
        .filter(|j| j.state.is_running() || j.background.is_some())
        .count();
    // The rows the window actually prints. The cap is what makes a held count larger than a printed
    // one even when the `all` rule withholds nothing, so the note has to be measured against this.
    let printed = shown.len().min(CHILD_ROWS_SHOWN);
    let mut head = format!(
        "\n  {} — {}{}{}",
        label,
        counted(shown.len(), "open job", "open jobs"),
        if live.is_empty() && fired.is_empty() {
            String::new()
        } else {
            format!(
                ", {} watching, {} fired",
                counted(live.len(), "monitor", "monitors"),
                fired.len()
            )
        },
        if held > printed {
            format!(" ({} more not listed)", held - printed)
        } else {
            String::new()
        },
    );
    head.push(':');
    let mut out = head;
    for j in shown.iter().take(CHILD_ROWS_SHOWN) {
        out.push_str(&job_row_said(j, said, Some(label)));
    }
    for m in &live {
        out.push_str(&format!(
            "  {} — watching {}\n    child: {}\n    owner: {} — {}\n    declared by: {}; {} left of a \
             {:.0}s ttl\n",
            m.name,
            m.watch.describe(),
            label,
            m.owner,
            m.owner.kind.reaped_when(),
            m.declared_by,
            m.remaining().map(secs).unwrap_or_else(|| "none".into()),
            m.ttl().as_secs_f32(),
        ));
    }
    for f in &fired {
        out.push_str(&format!(
            "  {} — was watching {} — {} (child: {})\n",
            f.name,
            f.watch,
            f.fired.word(),
            label
        ));
    }
    out
}

/// `job_list`, with the runner that can hand over a RUNNING child's process table. Without one the
/// listing is this session's own and nothing else — the honest answer for a seat that starts no
/// children.
#[derive(Default)]
pub struct JobList {
    tasks: Option<std::sync::Arc<dyn super::task::TaskRunner>>,
}

impl JobList {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read a RUNNING child's jobs too, tagged with the child. The runner is the only thing that
    /// knows which children are still here, and the listing must not show a child whose thread has
    /// ended: its jobs went with its session.
    pub fn with_tasks(tasks: std::sync::Arc<dyn super::task::TaskRunner>) -> Self {
        Self { tasks: Some(tasks) }
    }
}

impl Tool for JobList {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "job_list",
            "List the commands this session has started, what state each is in, how \
             much output it has produced and which scope owns it — plus every monitor \
             that is watching and every one that has settled with the reason it did, \
             every job that was moved to a different scope, and what every scope that \
             has already ended killed on its way out. **Only the ACTIVE jobs are listed \
             by default** — the ones whose completion has not arrived — because a listing \
             that leads with forty finished `grep`s buries the one job anybody acts on; \
             how many were left out is always stated. `all` includes the settled ones, and \
             `scope` shows one scope's. A running job's row is read from its cgroup: the \
             processes in it and what they are, whether its leader is still one of them, \
             what it has burned the CPU for since the last listing, and what its memory is \
             doing at its cap, including processes the kernel killed there and how recently. \
             A job whose shell wrote OSC 133 prompt marks gets a `marks:` line: how many lines \
             its own output closed, and the last few with the exit code each answered with and \
             how long its output was open. The line's absence means nothing marked anything, not \
             that every line passed. \
             **Those pids are the host's and your shell cannot see them — it has its own PID \
             namespace — so `ps` and `kill` prove nothing about a job; use `job_list` and \
             `job_kill`.** This reads cgroup membership, so it has no pattern that could \
             match the process asking. A session that starts children sees their open work here \
             too, each row tagged `child:` with the child's name and read-only — the handle is the \
             child's, so `job_kill` at this session refuses it. A child whose thread has ended is \
             not listed at all.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "scope": {"type": "string", "description": "Show only jobs owned by this scope: `turn`, `session`, or an explicit scope's name. A child's work is listed only in the unscoped listing - a child's jobs live in the child's own scopes."},
                    "all": {"type": "boolean", "description": "Include the jobs that have already settled. Off by default: without it the listing is the ACTIVE jobs only, with the number hidden stated. For your RUNNING children this adds their backgrounded jobs and their fired monitors; a child's finished one-shot commands are never listed here."}
                }
            }),
            // Reads the harness's own tables and changes nothing. Clause 4 says
            // declare the widest thing it CAN do, and this one cannot do anything.
            Access::Read,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(host) = ctx.backend.processes() else {
            return no_process_host(ctx);
        };
        let want = args.get("scope").and_then(|v| v.as_str());
        // Active by default: the one job anybody acts on must not be buried under the
        // session's history, and the count of what was hidden is printed, not silent.
        let everything = args.get("all").and_then(|v| v.as_bool()).unwrap_or(false);
        let all = host.jobs();
        let in_scope: Vec<_> = all
            .iter()
            .filter(|j| want.is_none_or(|w| j.owner.kind.as_str() == w || j.owner.name == w))
            .collect();
        let running: Vec<_> = in_scope
            .iter()
            .copied()
            .filter(|j| j.state.is_running())
            .collect();
        let jobs: Vec<&_> = if everything {
            in_scope.clone()
        } else {
            running.clone()
        };

        let mut body = String::new();
        // A RUNNING child's open work, gathered BEFORE the opening line, which has to know it
        // exists. Read-only: every row names its child, and a child's handle is refused at
        // `job_kill` from here.
        let mut child_rows = String::new();
        // Not under a `scope`: that word names one of THIS session's scopes, and a child's jobs
        // live in the child's — filtering them by the parent's scope name would answer a question
        // nobody asked, in a vocabulary that is not theirs.
        if let Some(tasks) = self.tasks.as_ref().filter(|_| want.is_none()) {
            for ch in tasks.child_hosts() {
                let watches = ch.host.monitors().map(|m| (m.list(), m.firings()));
                child_rows.push_str(&child_listing(
                    &ch.label,
                    ch.host.jobs(),
                    watches,
                    everything,
                    &mut std::collections::HashSet::new(),
                ));
            }
        }
        // The denominator, first and always: "0 jobs" under a filter is not the same fact
        // as "0 jobs", so the wording is a pure function and `job_list_summary` is asserted.
        body.push_str(&job_list_summary(
            want,
            everything,
            all.len(),
            in_scope.len(),
            running.len(),
            !child_rows.is_empty(),
        ));

        // What is the same for every row is said once: the pid caveat after the rows, and a
        // memory clause shared with an earlier row as a reference to it.
        let mut said = std::collections::HashSet::new();
        for j in &jobs {
            body.push_str(&job_row_said(j, &mut said, None));
        }

        if !child_rows.is_empty() {
            body.push_str(CHILDREN_LEAD);
            // The child's memory clauses are its own, so the parent's rows do not vouch for them.
            body.push_str(&child_rows);
        }
        if jobs.iter().any(|j| j.state.is_running()) || !child_rows.is_empty() {
            body.push_str(PID_CAVEAT);
        }

        // The scopes, so a listing shows what is open and what will reap it.
        let scopes = host.scopes();
        if !scopes.is_empty() {
            body.push_str(&format!(
                "\n{} open:\n",
                counted(scopes.len(), "scope", "scopes")
            ));
            for s in &scopes {
                body.push_str(&format!("  {} — {}\n", s, s.kind.reaped_when()));
            }
        }

        // The monitors, beside the jobs: "what is running and what is watching" is one
        // question, and a watcher nobody lists is a watcher nobody can reap.
        if let Some(monitors) = host.monitors() {
            let live = monitors.list();
            let done = monitors.firings();
            body.push_str(&format!(
                "\n{} watching, {} fired",
                counted(live.len(), "monitor", "monitors"),
                done.len()
            ));
            if live.is_empty() && done.is_empty() {
                body.push_str(
                    " — this session has declared none. That is a fact about this \
                     session, not evidence that nothing is worth watching.\n",
                );
            } else {
                body.push('\n');
            }
            for m in &live {
                body.push_str(&format!(
                    "  {} — watching {}\n    owner: {} — {}\n    declared by: {}; {} \
                     left of a {:.0}s ttl\n",
                    m.name,
                    m.watch.describe(),
                    m.owner,
                    m.owner.kind.reaped_when(),
                    m.declared_by,
                    m.remaining().map(secs).unwrap_or_else(|| "none".into()),
                    m.ttl().as_secs_f32(),
                ));
            }
            for f in &done {
                // Why it fired, not that it did. A firing whose record said only
                // "done" would have thrown away the answer it was declared to get.
                body.push_str(&format!(
                    "  {} — was watching {} — {}\n",
                    f.name,
                    f.watch,
                    f.fired.word()
                ));
            }
        }

        // The promotions: a job whose lifetime changed under the model is a fact somebody
        // has to be able to read back.
        let promotions = host.promotions();
        if !promotions.is_empty() {
            body.push_str(&format!(
                "\n{} moved to a different scope this session:\n",
                counted(promotions.len(), "job", "jobs")
            ));
            for p in &promotions {
                body.push_str(&format!("  {}\n", p.summary()));
            }
        }

        // THE REAP LOG. This is the part that makes the zero falsifiable: a scope
        // that ended and killed nothing and a scope that ended and killed three
        // are different rows, and neither of them is silence.
        body.push_str(&reaps_section(&host.reap_log()));

        if all.is_empty() {
            return Invocation::ok(body).with_note(
                "0 jobs started is not 0 processes on the box — it is a statement \
                 about this session only. `job_list` sees cgroup membership under \
                 this session's scopes and nothing else.",
            );
        }
        Invocation::ok(body)
    }
}

// -------------------------------------------------------------- job_output

pub struct JobOutput;

impl Tool for JobOutput {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "job_output",
            "Read what a job has written. Give `job`; optionally `offset` (an \
             absolute byte position, so it stays meaningful while the job keeps \
             writing) and `limit`. When this window has nothing in it and the job is \
             still running, `wait_seconds` holds THIS call open until a byte arrives or \
             the job ends — that is how a job's output is waited for, and it returns the \
             moment the first bytes come, not at the cap. The result always states which \
             bytes it is, out of how many the job has produced, and names the next offset \
             when there is more. This is where the rest of a capped `bash` result is.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "job": {"type": "string", "description": "The job to read: its id (`j65`) or the name the agent stated when it backgrounded the work (`release-build`)."},
                    "offset": {"type": "integer", "description": "Absolute byte offset to start at. Defaults to the beginning of what is still retained."},
                    "limit": {"type": "integer", "description": "How many bytes to return."},
                    "wait_seconds": {"type": "integer", "description": format!("Wait up to this many seconds (capped at {MAX_OUTPUT_WAIT_SECS}) for the window to fill. Honoured only when the window is empty and the job is running: it comes back as soon as a byte arrives at `offset`, when the job ends, or at the cap — and the answer says which of the three. Omit it for an instant read.")}
                },
                "required": ["job"]
            }),
            Access::Read,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(host) = ctx.backend.processes() else {
            return no_process_host(ctx);
        };
        let Some(id) = args.get("job").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "job_output needs a job",
                "call `job_output` again with `job` set to a job id. `job_list` shows \
                 them.",
            );
        };
        // The id or the name the agent stated. See [`resolve_job`]: the id wins, and a
        // name that fits two jobs is refused rather than guessed at.
        let view = match resolve_job(host, id) {
            Ok(v) => v,
            Err(inv) => return inv,
        };
        let jid = view.id.clone();
        // The name every sentence about this job uses, once, so no branch can drift. The
        // sentences naming an ARGUMENT keep the bare id: only half of a label resolves.
        let label = view.label();
        let from = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
        let limit = args
            .get("limit")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_OUTPUT_BYTES);
        // The wait, and the shape a bad one is told in: a `wait_seconds` that does not parse
        // must not come back as *asked to wait, got nothing*, which is the answer this whole
        // argument exists to replace.
        let asked_wait = match args.get("wait_seconds") {
            None => 0,
            Some(v) => match v.as_u64() {
                Some(n) => n,
                None => {
                    return Invocation::failed(
                        "`wait_seconds` is a whole number of seconds",
                        format!(
                            "{v} was given. Try `job_output` job=\"{id}\" \
                             wait_seconds={SUGGESTED_OUTPUT_WAIT_SECS} — it comes back the \
                             moment the job writes, and at the latest after \
                             {MAX_OUTPUT_WAIT_SECS}s. Nothing was waited for.",
                        ),
                    );
                }
            },
        };
        let wait_secs = asked_wait.min(MAX_OUTPUT_WAIT_SECS);
        // How the answer names the time it was given: a clamped request is not reported as the
        // one the caller wrote.
        let asked_phrase = if asked_wait > MAX_OUTPUT_WAIT_SECS {
            format!("{MAX_OUTPUT_WAIT_SECS}s cap ({asked_wait}s were asked for)")
        } else {
            format!("{wait_secs}s")
        };

        // A redirected job's capture is empty by construction, so neither a read nor a wait can
        // fill it: this is known before any waiting is considered, rather than after a wait
        // that could only ever reach its cap.
        let redirected = crate::builtins::output_redirect_path(&view.command);
        let mut slice = match host.output(&jid, from, limit) {
            Ok(s) => s,
            Err(e) => return Invocation::failed(e.to_string(), String::new()),
        };

        // An empty window over a still-running job is where a reader reaches for a `sleep` —
        // the single biggest source of stuck points this tool has. `wait_seconds` is the verb
        // for that moment, so the wait happens HERE, before the emptiness is reported, and the
        // answer is the same window read again.
        let mut waited: Option<WaitedFor> = None;
        if wait_secs > 0
            && limit > 0
            && slice.bytes.is_empty()
            && redirected.is_none()
            && view.state.is_running()
        {
            ctx.progress(format!(
                "waiting {wait_secs}s for `{label}` to write: {} bytes so far",
                view.produced
            ));
            let w = wait_for_first_bytes(ctx, host, &jid, from, Duration::from_secs(wait_secs));
            if let WaitedFor::Gone { took } = w {
                return Invocation::failed(
                    format!(
                        "`{label}` left the job table during the {} this call waited",
                        secs(took)
                    ),
                    format!(
                        "Nothing here is an answer about the job: no ending and no bytes were \
                         observed. A finished job is reaped from the table and its completion \
                         arrives separately, so `job_list` is where its row is now, under \
                         `reaped:`. The job was not touched."
                    ),
                );
            }
            // The operator cut this wait short, which is its own answer: not a cap that passed
            // and not a job that wrote nothing forever. They have something to say, and that is
            // the next thing to read.
            if let WaitedFor::Interrupted { took } = w {
                let state = host
                    .job(&jid)
                    .map(|v| v.state_phrase())
                    .unwrap_or_else(|| "no longer in this session's table".to_string());
                return Invocation::abstained(
                    format!("the wait for `{label}`'s first bytes was interrupted"),
                    format!(
                        "the operator asked for the floor {} into this call's wait. `{label}` is \
                         {state} and was NOT touched. They have something to say; read it before \
                         waiting again — `job_output` job=\"{id}\" reads whatever it has by now.\n\n\
                         command: {}\n",
                        secs(took),
                        clip(&view.command, 200),
                    ),
                );
            }
            slice = match host.output(&jid, from, limit) {
                Ok(s) => s,
                Err(e) => return Invocation::failed(e.to_string(), String::new()),
            };
            waited = Some(w);
        }
        // The view every sentence below speaks from: after a wait the one taken before it is
        // stale by exactly the wait.
        let view = match &waited {
            Some(_) => host.job(&jid).unwrap_or(view),
            None => view,
        };
        let denominator = slice.denominator(&jid, &label);
        // The model has read this job's output. An ENDED job's output is its ending, so the daemon
        // records that delivery and a restart does not list it as unreported. A running job's
        // window is not its ending, so it reports nothing.
        if !view.state.is_running() {
            ctx.read_a_completion(&jid.0);
        }

        // A job that has written nothing is not an empty answer about its output: whether
        // it is still running decides what that means. Three cases, not two. (A window that is
        // empty because the offset is past the end is the second case, not this one: the job HAS
        // written, just not at the byte the caller asked about, and the answer keeps the byte
        // counts that say so.)
        if slice.produced == 0 {
            // A redirected job captured nothing, which is not the same answer as writing
            // nothing: its output went to a file, so sending the model to poll would be wrong.
            if let Some(path) = redirected {
                return Invocation::abstained(
                    format!("`{label}`'s output goes to `{path}`, not to its window"),
                    format!(
                        "`{label}` was started with its stdout redirected to `{path}`, so the \
                         job's capture is empty by construction — this is not a job that \
                         wrote nothing and not a window that has not filled yet. Read the \
                         file with `read`, or `tail -n` it with `bash`.\n\n{} That never \
                         depended on the capture, so do not poll for it with a `sleep` or a \
                         loop.\n\ncommand: {}\n",
                        super::DELIVERED,
                        clip(&view.command, 200),
                    ),
                );
            }
            // What a wait adds to any of these: it spent the time, and which of its endings
            // it got is the fact the reader acts on. Empty when no wait ran.
            let wait_line = match &waited {
                None => String::new(),
                Some(w) => format!(
                    "This call waited {} of the {} it was given, and {}.",
                    secs(w.took()),
                    asked_phrase,
                    w.ended_on()
                ),
            };
            let why = if view.state.is_running() {
                format!(
                    "`{label}` is still running ({} elapsed) and has written nothing yet. \
                     That is not evidence that it will not.\n{}\
                     To wait for its first bytes here instead of reading again: {}. \
                     {} {}\n{}",
                    secs(view.elapsed),
                    if wait_line.is_empty() {
                        String::new()
                    } else {
                        format!("{wait_line}\n")
                    },
                    // The cap for a reader that already waited once and wants to do it again;
                    // the shorter suggestion for one that has not tried the verb yet.
                    wait_call(
                        &jid.0,
                        if waited.is_some() {
                            MAX_OUTPUT_WAIT_SECS
                        } else {
                            SUGGESTED_OUTPUT_WAIT_SECS
                        }
                    ),
                    super::DELIVERED,
                    super::NO_POLL,
                    live_lines(&view)
                )
            } else if view.state.never_ran() {
                format!(
                    "`{label}` never ran — {} — so there is no output and nothing to read: \
                     not an empty result, an absent run. The command was not started at \
                     all, so nothing here is a measurement of what it would have done.",
                    view.state.word()
                )
            } else {
                format!(
                    "`{label}` {} and wrote nothing at all.{}{}",
                    view.state.word(),
                    match view.state.partial() {
                        Some(p) => format!(" {p}"),
                        None => String::new(),
                    },
                    // About this call, not about the job, so it goes after the ending.
                    if wait_line.is_empty() {
                        String::new()
                    } else {
                        format!("\n{wait_line}")
                    }
                )
            };
            return Invocation::abstained(
                format!("`{label}` has produced no output"),
                format!("{why}\n\ncommand: {}\n", clip(&view.command, 200)),
            );
        }

        let mut inv = Invocation::ok(format!(
            "{}\n[{} — {}]\n{}{}{}{}{}",
            slice.text(),
            view.state_phrase(),
            denominator,
            // The wait this window is the answer to: the reader asked for up to its cap and got
            // the bytes sooner. That early return is the fact that tells this verb apart from a
            // poll, so it is said next to the bytes rather than left to be inferred. Worded about
            // the WINDOW, because a window can be empty at an offset while the job has written
            // plenty before it.
            match &waited {
                Some(w) => format!(
                    "This window was empty when the call began; it waited {} of the {} it was \
                     given, and {}.\n",
                    secs(w.took()),
                    asked_phrase,
                    w.ended_on()
                ),
                None => String::new(),
            },
            if view.state.is_running() {
                // The age beside the fact: "still running" without one cannot be told from a job
                // running for ten minutes. Same `secs` every job row already uses.
                format!(
                    "`{label}` is still running ({}); this window is what it had written \
                     when it was read. {} {}\n",
                    secs(view.elapsed),
                    super::DELIVERED,
                    super::NO_POLL
                )
            } else {
                String::new()
            },
            // A killed job's window is what it had written when the harness ended it, not a
            // finish: said here because this is the reader a model takes for the answer.
            // The fact only: the rest of the sentence names this call and its siblings.
            match view.state.partial() {
                Some(p) => format!(
                    "`{label}`: {}\n",
                    p.split_once(" `job_output`").map_or(p, |(fact, _)| fact)
                ),
                None => String::new(),
            },
            // The window is bounded and the file is not, so the reader is told where the rest
            // is. Named as a place the bytes are, not as a tool: a confined session cannot
            // read outside its view.
            match &view.output_file {
                Some(f) => format!(
                    "[all of it is also in `{}`, from byte {} of this job's output; the window \
                     keeps the last 8 MiB]\n",
                    f.path, f.from
                ),
                None => String::new(),
            },
            // What its cgroup says, when it is still in one: read after the window, because
            // what the job has said and what it is doing are two answers to two questions.
            live_lines(&view)
        ));
        if let Some(f) = &view.output_file
            && let Some(why) = &f.problem
        {
            inv = inv.with_note(format!(
                "`{}` STOPPED GROWING at {} bytes — {why}. Everything after that point is only \
                 in this window, which keeps the last {} bytes.",
                f.path, f.bytes, slice.retained
            ));
        }
        if slice.dropped > 0 && from < slice.dropped {
            inv = inv.with_note(match &view.output_file {
                // The bytes are not gone, they are in the file - and saying *gone* over a job
                // that was promoted is the lie this whole note exists to stop.
                Some(f) => format!(
                    "offset {from} is behind what is still retained, so this window starts at \
                     {}. Those bytes are not lost: they are in `{}`, from byte {} of this job's \
                     output.",
                    slice.from, f.path, f.from
                ),
                None => format!(
                    "offset {from} is behind what is still retained, so this window \
                     starts at {} instead. Those bytes are gone: capture keeps the last \
                     {} bytes and this job outran that.",
                    slice.from, slice.retained
                ),
            });
        }
        inv
    }
}

/// The exact call that waits for a job's next bytes, with the handle spelled in it. Said
/// wherever a job is found running with nothing to show: an answer that only says *nothing yet*
/// is an answer a model replies to with a `sleep`, and a hint that names no call is a hint it
/// cannot paste. The handle is the bare id — only half of a label resolves.
fn wait_call(id: &str, secs: u64) -> String {
    format!("`job_output` job=\"{id}\" wait_seconds={secs}")
}

/// What a `wait_seconds` call spent its time on. Every arm carries how long, because the
/// difference between "it answered in 2s" and "it spent the whole cap" is the fact the reader
/// acts on, and the two look identical in the window they return.
enum WaitedFor {
    /// A byte appeared at or after the offset the caller asked about.
    Bytes { took: Duration },
    /// The job left `running` with this window still empty.
    Ended { took: Duration },
    /// The cap passed with the window still empty.
    Cap { took: Duration },
    /// The operator asked for the floor.
    Interrupted { took: Duration },
    /// The table stopped holding a job that was running a moment ago.
    Gone { took: Duration },
}

impl WaitedFor {
    fn took(&self) -> Duration {
        match self {
            WaitedFor::Bytes { took }
            | WaitedFor::Ended { took }
            | WaitedFor::Cap { took }
            | WaitedFor::Interrupted { took }
            | WaitedFor::Gone { took } => *took,
        }
    }

    /// What it ended on, in the few words the answer needs beside the time.
    fn ended_on(&self) -> &'static str {
        match self {
            WaitedFor::Bytes { .. } => "the first bytes arrived",
            WaitedFor::Ended { .. } => "the job ended during it",
            WaitedFor::Cap { .. } => "nothing arrived",
            WaitedFor::Interrupted { .. } => "the operator asked for the floor",
            WaitedFor::Gone { .. } => "the handle left the table",
        }
    }
}

/// Hold a call open until the job writes at or after `from`, or stops running.
///
/// The cheap question is `job`, not `output`: a local `job` reads the capture this process
/// holds, and a placed one is one small status query. `output` on a placed host tails the whole
/// file every time, so the wait counts bytes and reads them once, after it stops.
fn wait_for_first_bytes(
    ctx: &mut InvokeCtx<'_>,
    host: &dyn ProcessHost,
    jid: &JobId,
    from: u64,
    timeout: Duration,
) -> WaitedFor {
    const SLICE: Duration = Duration::from_millis(200);
    let started = std::time::Instant::now();
    loop {
        // Between every look, as `wait_greedily` does: the operator's Ctrl-B reaches this call
        // too, and a job whose first line is not coming is exactly the wait they cut short.
        if ctx.backend.promote_requested().is_some() || ctx.operator_waiting() {
            return WaitedFor::Interrupted {
                took: started.elapsed(),
            };
        }
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            return WaitedFor::Cap {
                took: started.elapsed(),
            };
        }
        match host.job(jid) {
            Some(v) if v.produced > from => {
                return WaitedFor::Bytes {
                    took: started.elapsed(),
                };
            }
            Some(v) if !v.state.is_running() => {
                return WaitedFor::Ended {
                    took: started.elapsed(),
                };
            }
            // A table that no longer holds a job that was running a moment ago. `job_wait`
            // calls that a harness defect and so does this: nothing here may be read as the
            // job's ending, because nothing observed one.
            None => {
                return WaitedFor::Gone {
                    took: started.elapsed(),
                };
            }
            Some(_) => std::thread::sleep(SLICE.min(left)),
        }
    }
}

// ---------------------------------------------------------------- job_wait

pub struct JobWait;

impl Tool for JobWait {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "job_wait",
            "Wait for a job to finish or a scope to empty. For a job this session \
             started in the background it returns AT ONCE — its completion is delivered \
             to you, and asking only makes it arrive the moment it ends; it blocks only \
             for a job or scope this session is not told about. Give `job` or `scope`, \
             and optionally `timeout_ms`; a deadline always applies. The three endings are reported as three different outcomes: it finished, \
             the deadline passed and it is still running, or nothing was ever there \
             to wait for. Use this instead of writing a `while ... sleep` loop — a \
             loop's condition can match the shell evaluating it, and a job id \
             cannot.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "job": {"type": "string", "description": "Wait for this job to leave the running state: its id (`j65`) or the name the agent stated (`release-build`)."},
                    "scope": {"type": "string", "description": "Wait for this scope's cgroup to empty: `turn`, `session`, or an explicit scope's name."},
                    "timeout_ms": {"type": "integer", "description": "How long to wait before returning with the thing still running."}
                }
            }),
            // Blocks the turn but starts nothing and stops nothing.
            Access::Read,
        )
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(host) = ctx.backend.processes() else {
            return no_process_host(ctx);
        };
        let job = args.get("job").and_then(|v| v.as_str());
        let scope = args.get("scope").and_then(|v| v.as_str());
        if job.is_some() && scope.is_some() {
            return Invocation::failed(
                "job_wait takes `job` or `scope`, not both",
                "they are different waits — one job leaving `running`, or a whole \
                 cgroup emptying — and doing both in one call would give one outcome \
                 for two questions. Nothing was waited on.",
            );
        }
        let timeout = Duration::from_millis(
            args.get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_WAIT_MS)
                .clamp(1, MAX_WAIT_MS),
        );

        match (job, scope) {
            (Some(id), None) => wait_on_job(ctx, host, id, timeout),
            (None, Some(name)) => wait_on_scope(ctx, host, name, timeout),
            _ => Invocation::failed(
                "job_wait needs something to wait for",
                "give `job` (a job id from `bash` or `job_list`) or `scope` (`turn`, \
                 `session`, or an explicit scope's name). There is deliberately no \
                 pattern argument: a pattern can match the process waiting on it, \
                 and a handle cannot.",
            ),
        }
    }
}

/// What a wait on a handle this session's own record explains is told: an ending, which is what a
/// wait is for. `LOST_AT_RESTART` is the row a restart leaves - no process ever reported it and
/// none will - so there is nothing to wait for and nothing is coming, which is exactly what the
/// model needs in place of a handle its live table no longer holds.
fn recorded_job_answer(id: &str, state: &str) -> Invocation {
    if state == letibot_tokencore::store::LOST_AT_RESTART {
        return Invocation::ok(format!(
            "`{id}` was LOST AT THE RESTART and will not report — the daemon that held it stopped \
             with it, so no process is running under this handle and no result is coming.\n\n\
             Nothing was waited for and nothing was killed. Its output, if any survived, is what \
             the daemon wrote down; a plan row waiting on `{id}` is freed by the wait check."
        ));
    }
    Invocation::ok(format!(
        "`{id}` had already {state} — this session's record says so, and it holds no process \
         under that handle any more, so there was nothing to wait for."
    ))
}

fn wait_on_job(
    ctx: &mut InvokeCtx<'_>,
    host: &dyn ProcessHost,
    id: &str,
    timeout: Duration,
) -> Invocation {
    // What an ended job's memory did, as one more line of its result: every
    // result reports its peak, which a wait is the result of.
    fn memory_line(v: Option<&JobView>) -> String {
        v.and_then(JobView::memory_clause)
            .map(|m| format!("\n  memory:  {m}"))
            .unwrap_or_default()
    }
    let before = match resolve_job(host, id) {
        Ok(v) => v,
        // A handle this table does not hold is not always a stranger: the session's own RECORD
        // says what became of a job a restart cut off. Answering `no job called j…` left the model
        // retrying a handle its own row explains, so a lost job is waited on for ever.
        Err(inv) => match ctx.job_fate(id) {
            Some(state) => return recorded_job_answer(id, &state),
            None => return inv,
        },
    };
    let jid = before.id.clone();
    // The name every sentence about this job uses, once, so no branch can drift. The lines
    // naming an ARGUMENT keep the bare id: only half of a label resolves.
    let label = before.label();
    // A backgrounded call's shell reports when it settles, and this is the door that sees it:
    // observed so the session's environment catches up with a run that outlived its call.
    let observe_shell_env = |ctx: &mut InvokeCtx<'_>, v: Option<&JobView>| {
        if let Some(report) = v.and_then(|v| v.env_report.clone()) {
            ctx.observe_shell_env(&report);
        }
    };
    // Presence, before absence. A job that already finished is not a wait that
    // succeeded; it is a wait there was nothing to do, and saying so keeps the two
    // apart.
    if !before.state.is_running() {
        observe_shell_env(ctx, Some(&before));
        return Invocation::ok(format!(
            "`{label}` had already {} before this wait began — {} elapsed, {} bytes of \
             output. Nothing was waited for. Read it with `job_output`.{}",
            before.state.word(),
            secs(before.elapsed),
            before.produced,
            memory_line(Some(&before))
        ));
    }

    // The harness already promises to tell the model when a watched job settles, so waiting
    // on one blocks the floor for an answer already in flight; the verb stays for jobs
    // nothing delivers. The watch is keyed by id, so a name resolves before it is asked.
    if ctx.completion_delivered(&jid.0) {
        // And asking is wanting: a result nothing in the plan waits on is held for the
        // next break, and a wait is the model saying this one is not that. So the daemon is told
        // to hand it over the moment it ends - which is what the sentence below promises.
        ctx.want_completion(&jid.0, crate::runtime::WantedNow::Awaited);
        return Invocation::ok(format!(
            "nothing to wait for: `{label}`'s completion reaches you on its own when it \
             ends — the daemon is already watching it and, because you asked, will hand you \
             the result the moment it ends, unprompted. Waiting here would hold the floor for \
             a deadline while the answer you want is already in flight.\n  command: \
             {}\n  output:  {} bytes so far — read it with `job_output` job=\"{id}\"\n{}\n\
             Carry on with something else. `job_kill` stops it if you do not want it.",
            clip(&before.command, 160),
            before.produced,
            // What its cgroup says, so *carry on* is a decision a reader can make: a job with
            // 75 processes and CPU moving is not the same advice as one whose work is gone.
            live_lines(&before)
        ));
    }

    ctx.progress(format!(
        "waiting on `{label}`: {} bytes so far, deadline {}",
        before.produced,
        secs(timeout)
    ));
    // The operator can cut a wait short, and this is the wait they most want to cut: Ctrl-B
    // reaches `bash` and not a `job_wait` holding the floor. The job is already background,
    // so the deadline is spent in slices and the promote channel is read between them.
    let waited = match wait_greedily(ctx, host, &jid, timeout) {
        Ok(Some(w)) => w,
        // The operator asked for the floor. Not a failure and not a timeout: the
        // job is untouched and still theirs to read, and saying "timeout" here
        // would tell the model a deadline expired when none did.
        Ok(None) => {
            let now = host.job(&jid);
            return Invocation::ok(format!(
                "the operator interrupted this wait — `{label}` is still running and was \
                 NOT touched.\n  command: {}\n  output:  {} bytes so far — read it with \
                 `job_output` job=\"{id}\"\n\nThey have something to say; read it before \
                 waiting again.",
                clip(&before.command, 160),
                now.as_ref().map(|v| v.produced).unwrap_or(0)
            ));
        }
        Err(e) => return Invocation::failed(e.to_string(), String::new()),
    };
    let after = host.job(&jid);
    if matches!(waited, Waited::Happened { .. }) {
        observe_shell_env(ctx, after.as_ref());
    }
    match waited {
        Waited::Happened { state, took } => {
            // A job that was killed wrote what it wrote: the wait is the reader that says an
            // ending, so it says what kind of ending this is.
            let partial = state
                .as_ref()
                .and_then(|s| s.partial())
                .or_else(|| after.as_ref().and_then(|v| v.state.partial()));
            Invocation::ok(format!(
                "`{label}` {} after {}.\n  command: {}\n  output:  {} bytes — read it with \
                 `job_output` job=\"{id}\"{}{}",
                state.map(|s| s.word()).unwrap_or_default(),
                secs(took),
                clip(&before.command, 160),
                after.as_ref().map(|v| v.produced).unwrap_or(0),
                memory_line(after.as_ref()),
                partial.map(|p| format!("\n  {p}")).unwrap_or_default()
            ))
        }
        // A deadline is its own outcome and carries PROGRESS, not a liveness bit.
        // `ToolOutcome::Timeout` exists precisely so this cannot be mistaken for a
        // completion the caller can build on.
        Waited::Deadline {
            took,
            produced,
            since_last_output,
            silent,
        } => Invocation {
            outcome: letibot_transcript::ToolOutcome::Timeout,
            payload: format!(
                "`{label}` is STILL RUNNING after {}. This is not a failure and it is \
                     not a completion.\n  command: {}\n  produced: {produced} bytes so \
                     far\n  last wrote: {}\n{}\n{}It was not killed. Wait again with a \
                     longer `timeout_ms`, read what it has with `job_output`, or stop it with \
                     `job_kill`.",
                secs(took),
                clip(&before.command, 160),
                match since_last_output {
                    Some(d) => format!("{} ago", secs(d)),
                    None => "never — it has written nothing".into(),
                },
                // Re-read at the deadline: the view the wait started from is minutes old, and
                // a stale process count over a job whose work just changed is a wrong answer.
                live_lines(after.as_ref().unwrap_or(&before)),
                unmeasured_note(silent)
            ),
            notes: vec![],
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        },
        Waited::NeverStarted { .. } => Invocation::failed(
            format!("`{label}` was running a moment ago and the wait could not observe it"),
            "this is a harness defect rather than an answer about the job.".to_string(),
        ),
    }
}

/// What a wait that asked and was never answered says, or nothing when the host answered. The
/// sentence carries [`UNANSWERED_STATUS`], which is how the progress check reads this result as
/// one it cannot judge.
fn unmeasured_note(silent: bool) -> String {
    if !silent {
        return String::new();
    }
    format!(
        "  {UNANSWERED_STATUS}, so nothing here says the job is stuck: that machine did not \
         answer, and this is a fact about the connection rather than the work.\n\n"
    )
}

/// Spend `timeout` on `jid` in slices, watching the promote channel between them.
/// `Ok(None)` means the operator asked for the floor before the job settled.
fn wait_greedily(
    ctx: &mut InvokeCtx<'_>,
    host: &dyn ProcessHost,
    jid: &JobId,
    timeout: Duration,
) -> Result<Option<Waited>, crate::exec::ExecError> {
    const SLICE: Duration = Duration::from_millis(250);
    let started = std::time::Instant::now();
    // Every slice asked, and every slice answered: a wait whose slices were all silence learnt
    // nothing about the job, and the result carries that so the progress check can read it.
    let (mut asked, mut answered) = (false, false);
    loop {
        // Checked before the first slice as well as between them: a request that arrived
        // while the model was choosing this tool is early, not stale.
        if ctx.backend.promote_requested().is_some() || ctx.operator_waiting() {
            return Ok(None);
        }
        let left = timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            // The deadline the caller asked for, reported against the whole wait
            // rather than the last slice of it.
            let j = host.job(jid);
            return Ok(Some(Waited::Deadline {
                took: started.elapsed(),
                produced: j.as_ref().map(|v| v.produced).unwrap_or(0),
                since_last_output: j.as_ref().and_then(|v| v.since_last_output),
                silent: asked && !answered,
            }));
        }
        match host.wait_job(jid, left.min(SLICE))? {
            // A slice that expired is not the wait expiring; go round again.
            Waited::Deadline { silent, .. } => {
                asked = true;
                answered |= !silent;
                continue;
            }
            settled => return Ok(Some(settled)),
        }
    }
}

fn wait_on_scope(
    ctx: &mut InvokeCtx<'_>,
    host: &dyn ProcessHost,
    name: &str,
    timeout: Duration,
) -> Invocation {
    let Some(sid) = resolve_scope(host, name) else {
        return unknown_scope(host, name);
    };
    ctx.progress(format!(
        "waiting on scope `{sid}`, deadline {}",
        secs(timeout)
    ));
    match host.wait_scope(&sid, timeout) {
        Ok(Waited::Happened { took, .. }) => Invocation::ok(format!(
            "scope `{sid}` is empty after {}. It held at least one process while this \
             wait was running, and now holds none — so this is a finish and not a \
             boot window.",
            secs(took)
        )),
        Ok(Waited::Deadline { took, .. }) => Invocation {
            outcome: letibot_transcript::ToolOutcome::Timeout,
            payload: format!(
                "scope `{sid}` STILL HOLDS {} after {}. Nothing was \
                 killed. `job_list` shows what is in it; `job_kill` with \
                 scope=\"{name}\" ends it.",
                counted(
                    host.jobs()
                        .iter()
                        .filter(|j| j.scope.path.starts_with(&sid.path) && j.state.is_running())
                        .count(),
                    "process",
                    "processes"
                ),
                secs(took)
            ),
            notes: vec![],
            edits: Vec::new(),
            needs_in_view: Vec::new(),
            media: None,
        },
        // The seat brief's rule as an outcome: only count absence after presence.
        Ok(Waited::NeverStarted {
            waited_for_presence,
        }) => Invocation::failed(
            format!("scope `{sid}` never held a process, so its emptiness proves nothing"),
            format!(
                "nothing was ever seen in `{sid}` during the {} this waited for \
                 presence. An empty scope before startup is a BOOT WINDOW, not a \
                 finish — reporting it as \"done\" is the failure this outcome exists \
                 to prevent. Start the work first and keep its job id, then wait on \
                 that: `job_wait` with `job` needs no presence check because a job id \
                 only exists once the process does.",
                secs(waited_for_presence)
            ),
        ),
        Err(e) => Invocation::failed(e.to_string(), String::new()),
    }
}

// -------------------------------------------------------------- job_extend

/// The longest deadline `job_extend` accepts: a week. Past that the number is a typo, and a caller
/// asking for one is asking to forget the job rather than to wait for it.
pub const MAX_EXTEND: Duration = Duration::from_secs(7 * 24 * 3600);

/// What `job_extend` gives a job that asked for no number: an hour, which is longer than any turn
/// and shorter than a shift.
pub const DEFAULT_EXTEND: Duration = Duration::from_secs(3600);

/// `job_extend` bounds a running job from now. The way out of the harness's own two clocks: a
/// background job starts with no deadline at all, and one that has gone quiet enough to be called
/// dead can be told to expect longer instead of being ended at the end of its window.
pub struct JobExtend;

impl Tool for JobExtend {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "job_extend",
            "Give a running job a hard deadline, or move the one it already has. **A \
             background job has NO deadline of its own** — it runs until it ends, until you stop \
             it with `job_kill`, or until the dead check ends it (no output and no CPU for \
             `[exec] job_dead_after_seconds`, thirty minutes by default). `deadline` is seconds \
             from now and is a hard limit: when it passes the job is killed and its result says \
             its output is partial. A job with a deadline is not ended by the dead check, so this \
             is also the answer to *it is silent but working — leave it alone*. Read what a job \
             has written with `job_output`; `job_list` shows what is running.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "job": {"type": "string", "description": "The job to bound: its id (`j65`) or the name the agent stated when it backgrounded the work (`release-build`)."},
                    "deadline": {"type": "integer", "description": "Seconds from now. Defaults to 3600 (an hour), at most 604800 (a week). The job is killed when it passes, and the result says the output is partial."}
                },
                "required": ["job"]
            }),
            // It decides when this session's work is stopped. That is an effect on processes, not
            // a read of them, so it is declared as one; the session's own job is `owns_target`'s.
            Access::Exec,
        )
    }

    fn owns_target(&self, backend: &dyn ExecBackend, args: &Value) -> bool {
        owns_a_job(backend, args)
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(host) = ctx.backend.processes() else {
            return no_process_host(ctx);
        };
        let Some(asked) = args.get("job").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "job_extend needs a job",
                "call it again with `job` set to a job id or the name you gave it. `job_list` \
                 shows what is running.",
            );
        };
        let view = match resolve_job(host, asked) {
            Ok(v) => v,
            Err(inv) => return inv,
        };
        if !view.state.is_running() {
            return Invocation::not_run(
                format!("`{}` has already {}", view.label(), view.state.word()),
                format!(
                    "An ended job has no clock to move, so nothing was changed. Its output is \
                     what it wrote: `job_output` with job=\"{}\" reads it.",
                    view.id.0
                ),
            );
        }
        let wanted = match args.get("deadline") {
            None | Some(Value::Null) => DEFAULT_EXTEND.as_secs(),
            Some(v) => match v.as_u64() {
                Some(0) => {
                    return Invocation::failed(
                        "`deadline` is 0",
                        "A deadline of zero would kill the job now, which is what `job_kill` is \
                         for. Give it seconds (`deadline: 3600`), or leave it out for an hour.",
                    );
                }
                Some(s) => s,
                None => {
                    return Invocation::failed(
                        format!("`deadline` is `{v}`, which is not a number of seconds"),
                        "Give `deadline` as a whole number of seconds from now, or leave it out \
                         for an hour.",
                    );
                }
            },
        };
        let want = Duration::from_secs(wanted).min(MAX_EXTEND);
        match host.extend_deadline(&view.id, want) {
            Some(after) => Invocation::ok(format!(
                "`{}` now has a hard deadline {} from now. It is not ended by the dead check any \
                 more: it runs until it ends, or until the deadline passes — and then its result \
                 says its output is partial. `job_kill` ends it at once. It had written {} bytes \
                 when this call was made.\n",
                view.label(),
                secs(after),
                view.produced
            )),
            // A job of jobs has no clock of its own: its branches carry their deadlines on the
            // machines that run them, and a second answer here would be one too many.
            None => Invocation::failed(
                format!(
                    "`{}` carries no deadline this session can move",
                    view.label()
                ),
                format!(
                    "Nothing was changed. `{}` is a job of jobs — each branch carries its own \
                     deadline on the machine that runs it, so the clock to move is that one. \
                     `job_kill` ends every branch; `job_output` reads the per-host progress; \
                     `job_wait` blocks on the table.\n",
                    view.label()
                ),
            ),
        }
    }
}

// ---------------------------------------------------------------- job_resume

/// `job_resume` thaws a job the disk floor froze. Nothing else freezes a job.
pub struct JobResume;

impl Tool for JobResume {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "job_resume",
            "Let a job the disk floor FROZE go on. When a filesystem a job writes to drops below \
             `[exec] disk_floor`, the top writers are frozen (every process stopped, nothing \
             lost) and their row says which filesystem and how much they wrote. Free space \
             first, then call this; `job_kill` ends the job instead.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "job": {"type": "string", "description": "The frozen job: its id (`j65`) or the name it was given."}
                },
                "required": ["job"]
            }),
            // It changes what a frozen process does next: an effect on processes, and the session's
            // own job is `owns_target`'s.
            Access::Exec,
        )
    }

    fn owns_target(&self, backend: &dyn ExecBackend, args: &Value) -> bool {
        owns_a_job(backend, args)
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let Some(host) = ctx.backend.processes() else {
            return no_process_host(ctx);
        };
        let Some(asked) = args.get("job").and_then(|v| v.as_str()) else {
            return Invocation::failed(
                "job_resume needs a job",
                "call it again with `job` set to a job id or the name you gave it. `job_list` \
                 shows which jobs are frozen.",
            );
        };
        let view = match resolve_job(host, asked) {
            Ok(v) => v,
            Err(inv) => return inv,
        };
        match host.resume_job(&view.id) {
            Ok(said) => Invocation::ok(format!("{said}\n")),
            Err(why) => Invocation::not_run(
                format!("`{}` was not resumed", view.label()),
                format!("{why}. Nothing was changed.\n"),
            ),
        }
    }
}

// ---------------------------------------------------------------- job_kill

/// `job_kill` stops a job or a subagent, and the two are stopped differently: a job is
/// reaped (a cgroup, a pid, descendants), a subagent is interrupted, since it owns no
/// process and the turn it runs is the only thing there is to stop.
pub struct JobKill {
    /// `None` when nothing here can start a subagent, which is the honest configuration
    /// for a harness driven without a session registry.
    tasks: Option<std::sync::Arc<dyn crate::builtins::task::TaskRunner>>,
}

impl JobKill {
    /// The no-subagent form: a session that cannot spawn one has nothing for the runner
    /// branch to reach, and `kill_subagent` says so by name rather than silently falling
    /// through to a job lookup that will also fail.
    pub fn new() -> JobKill {
        JobKill { tasks: None }
    }

    /// The daemon's form: the same runner `task` uses, so a handle this stops is a handle
    /// that tool handed out.
    pub fn with_tasks(tasks: std::sync::Arc<dyn crate::builtins::task::TaskRunner>) -> JobKill {
        JobKill { tasks: Some(tasks) }
    }

    /// Stop a subagent, or say why not. `actor` is WHO this door knows acted, carried by the door
    /// rather than read off anything else: a person's run names a person, a turn leaves the runner to
    /// decide, and a door that did not say is refused rather than guessed at.
    fn kill_subagent(&self, handle: &str, actor: Actor) -> Result<String, String> {
        let Some(r) = self.tasks.as_ref() else {
            return Err(format!(
                "no subagent `{handle}` can be stopped here: this session has no runner \
                 that starts them. Nothing was stopped."
            ));
        };
        match actor {
            Actor::Person => r.kill_by(handle, super::task::StopBy::Person),
            Actor::Session => r.kill(handle),
            // The one word this door must not invent is `person`: it is FINAL, so a wrong guess
            // would refuse a resume of a stop nobody asked for. Refusing is the cheap direction.
            Actor::Unsaid => Err(format!(
                "no subagent `{handle}` was stopped: the door this call came through did not say \
                 who asked, and whose stop it was is not a thing to guess. Nothing was stopped."
            )),
        }
    }

    /// The subagent half of `job_kill`: `Some` when the call was a child's, `None` to go on
    /// to the host's jobs. A name a child and a job share is refused naming both rather than
    /// guessed, the rule a name two jobs share already follows.
    fn route_subagent(&self, id: &str, jobs: &[JobView], actor: Actor) -> Option<Invocation> {
        use crate::builtins::task::{PickedChild, ambiguous_child, pick_child};
        let children = self
            .tasks
            .as_ref()
            .map(|r| r.children())
            .unwrap_or_default();
        // A door that did not say who acted stops no CHILD, and is told so rather than guessed for.
        // An id that resolves to nothing of a child's goes on to the host: this refusal must not
        // close that door, which is about processes and not about anyone's children.
        if actor == Actor::Unsaid {
            return match pick_child(&children, id) {
                PickedChild::Unknown => None,
                PickedChild::Ambiguous(many) => Some(ambiguous_child(id, &many)),
                PickedChild::One(handle) => Some(match self.kill_subagent(&handle, actor) {
                    Ok(said) => Invocation::ok(format!("{said}\n")),
                    Err(why) => {
                        Invocation::failed(format!("`{id}` was not stopped"), format!("{why}\n"))
                    }
                }),
            };
        }
        match pick_child(&children, id) {
            PickedChild::Ambiguous(many) => Some(ambiguous_child(id, &many)),
            PickedChild::One(handle) if handle != id.trim() => {
                if let Picked::One(i) = pick_job(jobs, id) {
                    let child = children
                        .iter()
                        .find(|c| c.handle == handle)
                        .map(|c| c.label())
                        .unwrap_or(handle);
                    return Some(Invocation::failed(
                        format!("`{id}` names a job and a subagent, so it does not name one"),
                        format!(
                            "  job: {}\n  subagent: {child}\n\nNothing was stopped. Use the \
                             handle of the one you mean.\n",
                            jobs[i].label()
                        ),
                    ));
                }
                self.kill_subagent(&handle, actor)
                    .ok()
                    .map(|said| Invocation::ok(format!("{said}\n")))
            }
            // An exact child's handle: the runner's answer is the answer, refusal included.
            // Falling through to the host would answer about a table nobody asked about.
            PickedChild::One(handle) => Some(match self.kill_subagent(&handle, actor) {
                Ok(said) => Invocation::ok(format!("{said}\n")),
                Err(why) => {
                    Invocation::failed(format!("`{id}` was not stopped"), format!("{why}\n"))
                }
            }),
            _ => self
                .kill_subagent(id, actor)
                .ok()
                .map(|said| Invocation::ok(format!("{said}\n"))),
        }
    }
}

impl Default for JobKill {
    fn default() -> Self {
        JobKill::new()
    }
}

impl Tool for JobKill {
    fn schema(&self) -> ToolSchema {
        ToolSchema::new(
            "job_kill",
            "Stop a job, a subagent, or everything in a scope. Give `job` or `scope`. \
             A job is killed by its cgroup, so every descendant the command started goes \
             with it and there is no pattern that could match something else. **A subagent \
             handle is stopped by interrupting the turn it is running** — a subagent owns \
             no process, so there is no pid or cgroup to report, and a `task_result` on it \
             afterwards says it was stopped rather than answered. The result lists what was \
             actually killed, and says whether anything survived. For a process this harness did not start, the `pkill` tool takes a pattern and kills by pid; not a shell \
             `pkill` or `kill`.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "job": {"type": "string", "description": "The job to stop: its id (`j65`) or the name the agent stated (`release-build`) — or a subagent, by its handle or its slug."},
                    "scope": {"type": "string", "description": "Kill everything in this scope: `turn`, `session`, or an explicit scope's name."}
                }
            }),
            // It ends processes. Clause 4 wants the widest thing it can do: another session's
            // child in the tree and the operator's own run are still exec. What the session itself
            // started goes to the gate by `owns_target`, and raises no card.
            Access::Exec,
        )
    }

    /// The session's own job, its own scope, or its own subagent - and a subagent only when THIS
    /// session started it. The slot table is the tree's, so a sibling's child resolves here as
    /// readily as its own, and it is not this session's to stop unasked.
    fn owns_target(&self, backend: &dyn ExecBackend, args: &Value) -> bool {
        use crate::builtins::task::{PickedChild, pick_child};
        let host = backend.processes();
        match (
            args.get("job").and_then(Value::as_str),
            args.get("scope").and_then(Value::as_str),
            host,
        ) {
            (Some(id), _, _) => {
                let children = self
                    .tasks
                    .as_ref()
                    .map(|r| r.children())
                    .unwrap_or_default();
                match pick_child(&children, id) {
                    PickedChild::One(handle) => {
                        children.iter().any(|c| c.handle == handle && c.own)
                    }
                    PickedChild::Ambiguous(many) => many.iter().all(|c| c.own),
                    // Nothing of a child's would be stopped, so whether a JOB is, is the table's
                    // answer: the resolution `invoke` falls through to.
                    PickedChild::Unknown => host.is_some_and(|h| owns_the_job(h, id)),
                }
            }
            (None, Some(name), Some(h)) => owns_the_scope(h, name),
            (None, Some(_), None) | (None, None, _) => false,
        }
    }

    fn invoke(&self, ctx: &mut InvokeCtx<'_>, args: &Value) -> Invocation {
        let job = args.get("job").and_then(|v| v.as_str());
        let scope = args.get("scope").and_then(|v| v.as_str());
        // A subagent first, and before the host is asked for: a session with no process host
        // must still be able to stop its own child, so this cannot sit behind `processes()`.
        // A child may be named by its slug, refused when a job answers to that name too.
        if let Some(id) = job {
            let jobs = ctx
                .backend
                .processes()
                .map(|h| h.jobs())
                .unwrap_or_default();
            // Who this door knows acted, carried by the door itself. `ctx.tty` is not that fact: it
            // says what console the command meets, and the daemon's own ungated doors are not a
            // person's act. See [`Actor`].
            let actor = ctx.actor;
            if let Some(done) = self.route_subagent(id, &jobs, actor) {
                return done;
            }
        }
        let Some(host) = ctx.backend.processes() else {
            // A host that cannot start processes has no jobs; the runner was asked above, so
            // the sentence names the missing host alone.
            return no_process_host(ctx);
        };
        // What the harness knows and `/proc` may not at the instant of the kill: a process
        // caught between fork and exec reads `[sh] (no command line)`.
        let mut asked_for: Option<String> = None;
        // Which job this was, in the spelling every other sentence uses ([`JobView::label`]);
        // the reaping record below names the cgroup, which answers a different question.
        let mut killed: Option<String> = None;
        let reaping = match (job, scope) {
            (Some(id), _) => {
                // The id or the name the agent stated - see [`resolve_job`].
                let view = match resolve_job(host, id) {
                    Ok(v) => v,
                    Err(inv) => return inv,
                };
                asked_for = Some(view.command.clone());
                killed = Some(view.label());
                host.kill_job(&view.id)
            }
            (None, Some(name)) => {
                let Some(sid) = resolve_scope(host, name) else {
                    return unknown_scope(host, name);
                };
                host.end_scope(&sid)
            }
            (None, None) => {
                return Invocation::failed(
                    "job_kill needs something to kill",
                    "give `job` (a job id from `bash` or `job_list`) or `scope` \
                     (`turn`, `session`, or an explicit scope's name). There is \
                     deliberately no pattern argument: `pkill -f X` is the call that \
                     matches the process making it, and a handle cannot. Nothing was \
                     killed.",
                );
            }
        };
        let r = match reaping {
            Ok(r) => r,
            Err(e) => return Invocation::failed(e.to_string(), String::new()),
        };

        // The record, verbatim. Not a "killed" boolean: the reader must tell an empty scope from a
        // reaper that did nothing. Each field once, with no summary line repeating them.
        let mut body = format!("scope: {}\n", r.scope);
        if let Some(job) = &killed {
            body.push_str(&format!("the job was: {job}\n"));
        }
        if let Some(cmd) = &asked_for {
            body.push_str(&format!("the command was: {}\n", clip(cmd, 200)));
        }
        body.push_str(&format!(
            "observed before the kill: {}\n",
            counted(r.observed.len(), "process", "processes")
        ));
        for p in &r.observed {
            body.push_str(&format!(
                "  pid {} {} — {}\n",
                p.pid,
                p.comm,
                clip(&p.label(), 140)
            ));
        }
        body.push_str(&format!(
            "mechanism: {}\nwaited {} for the cgroup to empty\nsurvivors after: {}\n\
             cgroup removed: {}\n",
            r.mechanism,
            secs(r.waited),
            if r.survivors.is_empty() {
                "none".to_string()
            } else {
                r.survivors
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            r.removed
        ));
        if let Some(n) = &r.note {
            body.push_str(&format!("note: {n}\n"));
        }

        if r.observed.is_empty() {
            // Instrument, do not congratulate. Nothing was there, and that is not
            // the same as having stopped something.
            return Invocation::ok(body).with_note(
                "nothing was running there, so nothing was killed. That is a \
                 different fact from having stopped something, and this call is not \
                 evidence that anything ever ran.",
            );
        }
        if !r.clean() {
            return Invocation::failed(
                format!(
                    "{} survived the kill of {}",
                    counted(r.survivors.len(), "process", "processes"),
                    r.scope
                ),
                body,
            );
        }
        Invocation::ok(body)
    }
}

/// The verb a count takes, for the sentence that puts one beside it: `1 job has settled`,
/// `3 jobs have settled`. The noun and the verb agree with the same number, so they are
/// picked the same way.
fn have(n: usize) -> &'static str {
    if n == 1 { "has" } else { "have" }
}

/// A count, said in words: `1 job`, `3 jobs`. A placeholder is for a writer who does not
/// know the number, and every caller here knows it.
fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The reap log's section, the count and its verb included. Pure, for `job_list_summary`'s
/// reason: a kill records a reaping, so the sentence a model reads after one is assertable
/// without a host or a cgroup tree.
fn reaps_section(reaps: &[crate::exec::Reaping]) -> String {
    let mut out = format!(
        "\n{} {} ended this session",
        counted(reaps.len(), "scope", "scopes"),
        have(reaps.len())
    );
    if reaps.is_empty() {
        out.push_str(
            " — so this session has reaped nothing yet. That is a fact about the \
             reaper, not evidence that nothing leaked.\n",
        );
        return out;
    }
    out.push_str(", and each recorded what it killed:\n");
    for r in reaps {
        out.push_str(&format!("  {}\n", r.summary()));
        if !r.survivors.is_empty() {
            out.push_str(&format!(
                "    SURVIVORS: {} — this reap did not finish the job\n",
                r.survivors
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    out
}

/// A scope name from the model to a scope this host has open.
pub(crate) fn resolve_scope(host: &dyn ProcessHost, name: &str) -> Option<ScopeId> {
    let open = host.scopes();
    if let Some(s) = open.iter().find(|s| s.name == name) {
        return Some(s.clone());
    }
    let kind = ScopeKind::parse(name)?;
    // The turn and session scopes are addressable by their kind, because that is
    // how the model was told about them in `bash`'s result.
    open.iter().find(|s| s.kind == kind).cloned()
}

pub(crate) fn unknown_scope(host: &dyn ProcessHost, asked: &str) -> Invocation {
    let open = host.scopes();
    let mut body = if open.is_empty() {
        "this session has 0 scopes open, so there is nothing to look in. A scope is \
         created by the first `bash` call that needs it."
            .to_string()
    } else {
        let mut s = format!(
            "this session has {} open:\n",
            counted(open.len(), "scope", "scopes")
        );
        for o in &open {
            s.push_str(&format!("  {} — {}\n", o, o.kind.reaped_when()));
        }
        s
    };
    body.push_str(
        "\nname one of those, or one of `turn`, `session`, `explicit` — there are \
         three kinds and no fourth.\n",
    );
    Invocation::failed(format!("no scope called `{asked}`"), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_tool_declares_its_access_honestly_and_lints_clean() {
        let tools: Vec<(&str, Access, String)> = vec![
            (
                "job_list",
                JobList::default().schema().access,
                JobList::default().schema().description,
            ),
            (
                "job_output",
                JobOutput.schema().access,
                JobOutput.schema().description,
            ),
            (
                "job_wait",
                JobWait.schema().access,
                JobWait.schema().description,
            ),
            (
                "job_kill",
                JobKill::new().schema().access,
                JobKill::new().schema().description,
            ),
        ];
        for (name, access, desc) in tools {
            assert_eq!(crate::schema::lint_description(&desc), vec![], "{name}");
            // Only the one that ends processes is gated. The three that read are
            // not, which is clause 4 as control flow rather than as a promise.
            let expected = if name == "job_kill" {
                Access::Exec
            } else {
                Access::Read
            };
            assert_eq!(access, expected, "{name}");
        }
    }

    #[test]
    fn no_tool_here_takes_a_pattern() {
        // Blocked rather than guarded: if this ever fails, somebody
        // added the argument that brings the whole failure mode back.
        for s in [
            JobList::default().schema(),
            JobOutput.schema(),
            JobWait.schema(),
            JobKill::new().schema(),
        ] {
            let names = s.param_names().join(",");
            for banned in ["pattern", "match", "name_regex", "grep", "cmdline"] {
                assert!(
                    !names.contains(banned),
                    "`{}` grew a `{banned}` argument — that is `pkill -f` with a JSON \
                     wrapper, and it can match the process calling it",
                    s.name
                );
            }
        }
    }

    /// The mark a wait leaves when the host answered no status query, and the fact that a result
    /// without it is a wait that did learn something. `harnessd`'s progress check reads the first.
    #[test]
    fn a_wait_nobody_answered_says_so_and_a_wait_that_did_does_not() {
        let silent = unmeasured_note(true);
        assert!(!silent.is_empty());
        assert!(status_went_unanswered(&silent), "{silent}");
        assert!(
            silent.contains("the connection") && silent.contains("not"),
            "it says what it is about instead: {silent}"
        );
        assert!(!status_went_unanswered(&unmeasured_note(false)));
        assert!(!status_went_unanswered(
            "`x` is STILL RUNNING after 2s. This is not a failure and it is not a completion."
        ));
    }

    /// A job, as the table holds it - every field a resolver does not read filled with
    /// something obvious, so a test says which facts it is about.
    fn view(id: &str, slug: Option<&str>) -> JobView {
        let scope = || ScopeId {
            kind: ScopeKind::Session,
            name: "s".into(),
            path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
        };
        JobView {
            id: JobId(id.into()),
            command: "cargo test".into(),
            slug: slug.map(|s| s.to_string()),
            scope: scope(),
            owner: scope(),
            cwd: "/".into(),
            pid: 1,
            background: Some(letibot_transcript::Backgrounding::Asked),
            state: crate::exec::JobState::Running,
            elapsed: Duration::from_secs(1),
            ran_for: None,
            produced: 0,
            since_last_output: None,
            memory_cap: crate::exec::MemoryCap::NotAsked,
            memory: None,
            output_file: None,
            env_report: None,
            marks: Vec::new(),
            holding: None,
            io: None,
            io_marks: Default::default(),
        }
    }

    /// The `job_list` description says a `marks:` line exists and what its absence means: a
    /// reader that never sees one must not conclude every line inside the job passed.
    #[test]
    fn the_listing_says_what_a_marks_line_means() {
        let d = JobList::default().schema().description;
        assert!(d.contains("`marks:` line"), "{d}");
        assert!(d.contains("nothing marked anything"), "{d}");
    }

    /// A job whose shell marked its prompts says what each line answered; one that marked nothing
    /// says nothing. The marks are read out of the job's own bytes, so their absence is an
    /// absence and not a row of zeros, and a long shell's tail is what fits on the row.
    #[test]
    fn a_row_says_what_the_shells_marks_said_and_stays_quiet_when_there_were_none() {
        let plain = job_row(&view("j1", None));
        assert!(!plain.contains("marks:"), "{plain}");

        let mut marked = view("j2", Some("shell"));
        marked.marks = vec![
            crate::exec::marks::Command {
                exit: Some(0),
                ran: Some(Duration::from_secs(2)),
                at: 11,
            },
            crate::exec::marks::Command {
                exit: Some(7),
                ran: None,
                at: 40,
            },
        ];
        let row = job_row(&marked);
        assert!(
            row.contains("marks:   2 commands marked: exit 0 in 2.0s, exit 7"),
            "{row}"
        );

        // A shell that has run twenty lines does not make twenty rows out of one listing.
        let mut many = view("j3", None);
        many.marks = (0..6)
            .map(|i| crate::exec::marks::Command {
                exit: Some(i),
                ran: None,
                at: i as u64,
            })
            .collect();
        let row = job_row(&many);
        assert!(
            row.contains("6 commands marked: exit 2, exit 3, exit 4, exit 5, +2 earlier"),
            "{row}"
        );
    }

    /// A running job's row carries what its cgroup wrote, read from `io.stat`; an ended one keeps
    /// its total; a frozen one says so.
    #[test]
    fn a_job_row_shows_the_bytes_it_wrote() {
        let dir = std::env::temp_dir().join(format!("letibot-iorow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cgroup.procs"), "").unwrap();
        std::fs::write(
            dir.join("io.stat"),
            // Not a real device number: the reading asks the host's sysfs whether a device is
            // under another, and 259:1 backs dm-crypt on some boxes.
            "4095:1 rbytes=0 wbytes=67108864 rios=0 wios=512 dbytes=0 dios=0\n",
        )
        .unwrap();
        let mut v = view("j1", Some("dd"));
        v.holding = Some(crate::exec::Holding::read_in(&dir, &dir, 0, None));
        let row = job_row(&v);
        assert!(row.contains("io:      64 MiB written, 512 writes"), "{row}");
        assert!(!row.contains("sampled"), "{row}");

        let mut ended = view("j2", None);
        ended.state = crate::exec::JobState::Exited { code: 0 };
        ended.io = Some(crate::exec::diskio::IoUse {
            stat: crate::exec::diskio::IoStat {
                wbytes: 1 << 30,
                wios: 9,
                ..Default::default()
            },
            source: crate::exec::diskio::IoSource::Sampled,
        });
        let row = job_row(&ended);
        assert!(row.contains("1 GiB written"), "{row}");
        assert!(row.contains("sampled from /proc"), "{row}");

        let mut frozen = view("j3", None);
        frozen.io_marks.frozen = Some("FROZEN by the disk floor: /build at 1 GiB free".into());
        assert!(job_row(&frozen).contains("io:      FROZEN by the disk floor"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn job_resume_is_an_exec_tool_with_a_clean_description() {
        let s = JobResume.schema();
        assert_eq!(s.access, Access::Exec);
        assert_eq!(crate::schema::lint_description(&s.description), vec![]);
    }

    /// A job the kernel ended at its cap says what ended it and names the cap, in one clause: that
    /// is the line the session gets for an OOM (G5), and it must not read as a finish.
    #[test]
    fn a_job_killed_at_its_cap_says_the_cap_and_not_a_finish() {
        let cap = 32 << 30;
        let mut v = view("j1", Some("fuzz"));
        v.state = crate::exec::JobState::Exited { code: 137 };
        v.memory_cap = crate::exec::MemoryCap::Capped(cap);
        v.memory = Some(crate::exec::MemoryUse {
            cap: Some(cap),
            current: 0,
            peak: 31 << 30,
            oom_kills: 3,
        });
        let clause = v.memory_clause().expect("a killed job says why it ended");
        assert!(clause.contains("KILLED at the cap"), "{clause}");
        assert!(
            clause.contains("of a 32 GiB cap"),
            "the line names the cap, because that is the number to raise: {clause}"
        );
        // A run that ended well inside its cap says nothing about memory: the peak on every row
        // would be a number the model pays for and cannot act on.
        v.memory = Some(crate::exec::MemoryUse {
            cap: Some(cap),
            current: 0,
            peak: 1 << 20,
            oom_kills: 0,
        });
        assert_eq!(v.memory_clause(), None);
    }

    /// A job is addressable by its id or by the name the agent stated, and the id wins.
    /// Nothing is a prefix or a guess: `release` is not a way to say `release-build`.
    #[test]
    fn a_job_resolves_by_its_id_or_by_the_name_the_agent_stated() {
        let table = vec![
            view("j1", Some("release-build")),
            view("j2", None),
            // A name that collides with another job's id. The id is the handle the daemon
            // mints, so it wins: a job whose name happens to be `j1` must not steal a call
            // for `j1`.
            view("j3", Some("j1")),
        ];
        let one = |asked: &str| match pick_job(&table, asked) {
            Picked::One(i) => table[i].id.0.clone(),
            Picked::Unknown => panic!("`{asked}` resolved to nothing"),
            Picked::Ambiguous(_) => panic!("`{asked}` was ambiguous"),
        };
        assert_eq!(one("j1"), "j1", "the id is the handle");
        assert_eq!(one("release-build"), "j1", "and the name is the agent's");
        assert_eq!(one("j2"), "j2", "a job nobody named is still addressable");
        assert_eq!(
            one("j3"),
            "j3",
            "by its own id, not by the id its name collides with"
        );

        for asked in ["release", "build", "release-build-2", "j"] {
            assert!(
                matches!(pick_job(&table, asked), Picked::Unknown),
                "`{asked}` was resolved by something other than the whole string"
            );
        }
        // An empty call names nothing. In particular it must not match the wire's spelling of
        // *nobody named this*, which is the empty string.
        assert!(matches!(pick_job(&table, ""), Picked::Unknown));
        assert!(matches!(pick_job(&table, "   "), Picked::Unknown));
        assert!(matches!(
            pick_job(&[view("j9", Some(""))], ""),
            Picked::Unknown
        ));
    }

    /// A name that fits two jobs is refused, not guessed at: acting on whichever sorted
    /// first would act on a job the caller did not name.
    #[test]
    fn a_name_that_fits_two_jobs_is_refused_rather_than_guessed() {
        let table = vec![view("j1", Some("tests")), view("j2", Some("tests"))];
        match pick_job(&table, "tests") {
            Picked::Ambiguous(ids) => assert_eq!(
                ids,
                vec![JobId("j1".into()), JobId("j2".into())],
                "both are named, so the caller can say which it meant"
            ),
            _ => panic!("a name two jobs answer to resolved to one of them"),
        }
        // The way out the refusal names is still unambiguous.
        assert!(matches!(pick_job(&table, "j1"), Picked::One(0)));
        assert!(matches!(pick_job(&table, "j2"), Picked::One(1)));
    }

    /// The miss for an id nothing holds: the subject names the id it refused, and the table it
    /// looked in is counted in words, so a table of one is not reported as `1 jobs`.
    #[test]
    fn an_unknown_job_names_the_id_and_counts_the_table_in_words() {
        let one = unknown_job(&[view("j1", None)], "j999");
        match &one.outcome {
            letibot_transcript::ToolOutcome::Failed { reason } => {
                assert_eq!(reason, "no job called `j999`")
            }
            other => panic!("a miss is a refusal: {other:?}"),
        }
        assert!(
            one.payload.starts_with("this session has 1 job:"),
            "{}",
            one.payload
        );
        let many = unknown_job(&[view("j1", None), view("j2", None)], "j999");
        assert!(
            many.payload.starts_with("this session has 2 jobs:"),
            "{}",
            many.payload
        );
    }

    /// A refusal names the job the way it was ASKED FOR, while the rows beneath it, which
    /// answer which job is which, are drawn by [`JobView::label`]. Asserted together
    /// because the point is the difference between them.
    #[test]
    fn a_refusal_names_the_name_it_refused_and_the_rows_beneath_it_are_labelled() {
        let table = vec![
            view("j1", Some("tests")),
            view("j2", Some("tests")),
            // A third, so the listing is not only the pair that collided.
            view("j3", Some("release-build")),
        ];
        let ids = match pick_job(&table, "tests") {
            Picked::Ambiguous(ids) => ids,
            _ => panic!("`tests` fits two jobs and must not resolve"),
        };
        let refused = ambiguous_job(&table, "tests", &ids);
        let reason = match &refused.outcome {
            letibot_transcript::ToolOutcome::Failed { reason } => reason.clone(),
            other => panic!("an ambiguous name is a refusal: {other:?}"),
        };
        assert!(
            reason.contains("`tests` is the name of 2 jobs"),
            "the refusal must say which name it refused: {reason}"
        );
        assert!(
            !reason.contains("tests · j1"),
            "a refusal must not answer with a label the caller never wrote: {reason}"
        );
        // The rows beneath it ARE labels: there the question is which job is which, and a
        // reader who has to pick one needs the name it was given.
        assert!(
            refused.payload.contains("tests · j1") && refused.payload.contains("tests · j2"),
            "the listing must label the jobs it is offering: {}",
            refused.payload
        );
        // And the way out is unchanged: the id, which identifies one job by construction.
        assert!(
            refused.payload.contains("Use the id"),
            "{}",
            refused.payload
        );
    }

    /// The default is the active jobs, and the count of what it hid is stated: a filter
    /// that silently drops forty settled jobs is the same defect as burying them.
    #[test]
    fn the_default_listing_is_the_active_jobs_and_says_what_it_hid() {
        let head = job_list_summary(None, false, 44, 44, 1, false);
        assert!(
            head.contains("1 of 44 jobs this session has started are still running"),
            "{head}"
        );
        assert!(head.contains("43 jobs settled and not listed"), "{head}");
        assert!(
            head.contains("`job_list` with `all: true`"),
            "the way back to the finished ones must be named: {head}"
        );
        assert!(
            !head.contains("Nothing is running"),
            "something IS running, so that clause is false here: {head}"
        );

        // With `all`, nothing is hidden and no note is owed - the count is the old one.
        let every = job_list_summary(None, true, 44, 44, 1, false);
        assert!(
            every.contains("44 jobs this session has started"),
            "{every}"
        );
        assert!(
            !every.contains("not listed") && !every.contains("all: true"),
            "`all` must not claim a hidden count or offer a way back: {every}"
        );

        // Nothing running is an answer, not an empty listing - and it leads, because the live
        // run of this default printed the same fact twice, one line apart (see the function).
        let idle = job_list_summary(None, false, 44, 44, 0, false);
        assert!(
            idle.starts_with("Nothing is running; 44 jobs have settled"),
            "{idle}"
        );
        assert!(
            idle.contains("`job_list` with `all: true` shows every one"),
            "{idle}"
        );
        assert!(
            !idle.contains("0 of 44"),
            "the accounting line would restate the answer: {idle}"
        );

        // And the scope arm keeps the same promise about what it hid *there*.
        let scoped = job_list_summary(Some("turn"), false, 44, 7, 2, false);
        assert!(
            scoped.contains("2 of 44 jobs this session started are still running in scope `turn`"),
            "{scoped}"
        );
        assert!(
            scoped.contains("5 settled jobs there are not listed"),
            "{scoped}"
        );
        let scoped_all = job_list_summary(Some("turn"), true, 44, 7, 2, false);
        assert!(
            scoped_all.contains("7 of 44 jobs this session started are in scope `turn`"),
            "{scoped_all}"
        );
        assert!(!scoped_all.contains("not listed"), "{scoped_all}");
    }

    /// A child's rows are capped, and the header counts what it did not print: one busy child must
    /// not push the rest of the parent's answer away, and silence about the rest is what made the
    /// listing untrustworthy.
    #[test]
    fn a_childs_rows_are_capped_and_the_header_says_so() {
        let many: Vec<JobView> = (0..CHILD_ROWS_SHOWN + 5)
            .map(|i| view(&format!("j{i}"), None))
            .collect();
        let text = child_listing(
            "build · s-me-sub-1",
            many,
            None,
            false,
            &mut std::collections::HashSet::new(),
        );
        assert!(text.contains("25 open jobs (5 more not listed)"), "{text}");
        assert_eq!(
            text.lines().filter(|l| l.starts_with("  child:")).count(),
            CHILD_ROWS_SHOWN,
            "exactly the cap is printed"
        );
        // Under the cap there is no note: a short answer says nothing about hiding anything.
        let few = child_listing(
            "build · s-me-sub-1",
            vec![view("j1", None)],
            None,
            false,
            &mut std::collections::HashSet::new(),
        );
        assert!(!few.contains("more not listed"), "{few}");
        // A child with nothing to show is no section at all - not an empty header, and not the
        // parent's answer turned into a list of idle children.
        assert!(
            child_listing(
                "build · s-me-sub-1",
                vec![JobView {
                    state: crate::exec::JobState::Exited { code: 0 },
                    background: None,
                    ..view("j1", None)
                }],
                None,
                false,
                &mut std::collections::HashSet::new(),
            )
            .is_empty(),
            "a finished one-shot is the child's own history"
        );
    }

    /// `Nothing is running` is a different sentence from `Nothing of your own is running`, and the
    /// second is the true one when a child is holding work.
    #[test]
    fn nothing_of_ones_own_is_said_when_a_child_holds_work() {
        let own = job_list_summary(None, false, 3, 3, 0, false);
        assert!(
            own.starts_with("Nothing is running; 3 jobs have settled"),
            "{own}"
        );
        let with_children = job_list_summary(None, false, 3, 3, 0, true);
        assert!(
            with_children.starts_with("Nothing of your own is running, and 3 jobs have settled"),
            "{with_children}"
        );
        assert!(
            with_children.contains("your RUNNING children hold open work"),
            "{with_children}"
        );
        assert!(
            !with_children.contains("all: true shows"),
            "it does not offer `all` as the way back to work that is already listed: {with_children}"
        );
        // With nothing settled behind it, the clause is not said.
        let idle = job_list_summary(None, false, 0, 0, 0, true);
        assert!(
            idle.starts_with("Nothing of your own is running;"),
            "{idle}"
        );
        assert!(!idle.contains("settled"), "{idle}");
    }

    /// The verb agrees with the count beside it, because a number in words is only half the
    /// sentence: `1 job has settled` and `43 jobs have settled` are the same fact, said two ways.
    #[test]
    fn a_verb_agrees_with_the_count_beside_it() {
        let one = job_list_summary(None, false, 1, 1, 0, false);
        assert!(
            one.starts_with("Nothing is running; 1 job has settled"),
            "{one}"
        );
        let many = job_list_summary(None, false, 3, 3, 0, false);
        assert!(
            many.starts_with("Nothing is running; 3 jobs have settled"),
            "{many}"
        );
        let scoped = job_list_summary(Some("turn"), false, 1, 1, 0, false);
        assert!(scoped.contains("1 job there has settled"), "{scoped}");
        // The one that is still running leaves a count of one settled behind it, and the
        // sentence has to be grammatical for that too.
        let rest = job_list_summary(None, false, 2, 2, 1, false);
        assert!(rest.contains("1 job settled and not listed"), "{rest}");
        assert!(!rest.contains("1 have"), "{rest}");
    }

    /// The line the reap log opens with: a kill ends the job's cgroup and records one reaping, so
    /// the listing says one scope has ended rather than that nothing was reaped.
    #[test]
    fn one_reaping_is_one_scope_that_has_ended() {
        let one = crate::exec::Reaping {
            scope: ScopeId {
                kind: ScopeKind::Session,
                name: "s".into(),
                path: std::path::PathBuf::from("/sys/fs/cgroup/x"),
            },
            at: std::time::SystemTime::now(),
            mechanism: crate::exec::HOST_KILL,
            observed: Vec::new(),
            survivors: Vec::new(),
            waited: Duration::ZERO,
            removed: true,
            note: None,
        };
        let said = reaps_section(std::slice::from_ref(&one));
        assert!(
            said.starts_with("\n1 scope has ended this session"),
            "{said}"
        );
        assert!(said.contains("recorded what it killed"), "{said}");

        let none = reaps_section(&[]);
        assert!(
            none.starts_with("\n0 scopes have ended this session"),
            "{none}"
        );
        assert!(none.contains("reaped nothing yet"), "{none}");
    }

    /// A count the tool already knows is said in words. `job(s)` is a form for a writer who
    /// does not know the number, and the number is right there - so both shapes are asserted
    /// through the opening line a `job_list` actually prints, and neither placeholder survives.
    #[test]
    fn a_count_is_said_in_words_not_a_placeholder() {
        // The singular and the plural, through the function the listing is rendered by.
        let one = job_list_summary(None, true, 1, 1, 1, false);
        assert!(
            one.contains("1 job this session has started"),
            "one job is `1 job`: {one}"
        );
        let many = job_list_summary(None, true, 3, 3, 3, false);
        assert!(
            many.contains("3 jobs this session has started"),
            "three jobs are `3 jobs`: {many}"
        );

        // The nouns no listing of this session's jobs has room for: a scope and a monitor.
        assert_eq!(counted(1, "job", "jobs"), "1 job");
        assert_eq!(counted(3, "job", "jobs"), "3 jobs");
        assert_eq!(counted(1, "scope", "scopes"), "1 scope");
        assert_eq!(counted(2, "monitor", "monitors"), "2 monitors");
        assert_eq!(counted(0, "scope", "scopes"), "0 scopes");
        assert_eq!(counted(4, "process", "processes"), "4 processes");

        for text in [one, many] {
            assert!(!text.contains("(s)"), "a count in a placeholder: {text}");
            assert!(!text.contains("(es)"), "a count in a placeholder: {text}");
        }
    }

    /// `job_kill` reaches a subagent through the runner, which is what makes its handle
    /// meaningful, and a session with no runner refuses by name instead of silently
    /// trying the host.
    #[test]
    fn job_kill_stops_a_subagent_through_its_runner() {
        use crate::builtins::task::{TaskRunner, TaskSpec, TaskStatus};

        /// The runner as a recorder: what it was asked to stop is the assertion.
        struct Recorded(std::sync::Mutex<Vec<String>>);

        impl TaskRunner for Recorded {
            fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
                Err("this runner starts nothing".into())
            }
            fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
                TaskStatus::Unknown
            }
            fn kill(&self, handle: &str) -> Result<String, String> {
                self.0.lock().expect("recorded").push(handle.to_string());
                Ok(format!("stopped `{handle}`"))
            }
        }

        // No runner: refused by name, and the refusal is about the runner rather than
        // about a job id - a model that read the other sentence would go looking for a
        // typo in a handle that is correct.
        let said = super::JobKill::new()
            .kill_subagent("s-1-sub-9", Actor::Session)
            .expect_err("a session with no runner cannot stop a subagent");
        assert!(said.contains("no runner"), "{said}");
        assert!(
            said.contains("s-1-sub-9"),
            "the refusal names the handle it was given: {said}"
        );

        let runner = std::sync::Arc::new(Recorded(Default::default()));
        let said = super::JobKill::with_tasks(runner.clone())
            .kill_subagent("s-1-sub-9", Actor::Session)
            .expect("the runner stopped it");
        assert!(said.contains("stopped"), "{said}");
        assert_eq!(
            runner.0.lock().expect("recorded").as_slice(),
            ["s-1-sub-9".to_string()],
            "the handle the model gave is the handle the runner was asked about"
        );

        // A refused stop is a refusal, not a sentence: whatever the runner says comes back
        // unchanged, so a daemon that refused cannot be reported as a state change.
        struct Refuser;

        impl TaskRunner for Refuser {
            fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
                Err("this runner starts nothing".into())
            }
            fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
                TaskStatus::Unknown
            }
            fn kill(&self, _handle: &str) -> Result<String, String> {
                Err("not attached".into())
            }
        }

        let refused = super::JobKill::with_tasks(std::sync::Arc::new(Refuser))
            .kill_subagent("s-1-sub-9", Actor::Session)
            .expect_err("a refused stop must not read as a stop");
        assert!(
            refused.contains("not attached"),
            "the runner's own words must reach the caller, unchanged: {refused}"
        );
    }

    /// `job_kill` takes a subagent's slug as it takes a job's name, and refuses a name two
    /// children share - or a child and a job share - without stopping anything. The runner must
    /// be asked about the HANDLE the name stands for.
    #[test]
    fn job_kill_stops_a_subagent_named_by_its_slug_and_refuses_a_shared_name() {
        use crate::builtins::task::{ChildName, TaskRunner, TaskSpec, TaskStatus};
        use letibot_transcript::ToolOutcome;

        struct Named(std::sync::Mutex<Vec<String>>);

        impl TaskRunner for Named {
            fn start(&self, _prompt: &str, _spec: &TaskSpec) -> Result<String, String> {
                Err("this runner starts nothing".into())
            }
            fn collect(&self, _handle: &str, _timeout: std::time::Duration) -> TaskStatus {
                TaskStatus::Unknown
            }
            fn children(&self) -> Vec<ChildName> {
                [
                    ("s-1-sub-1", "fix-login"),
                    ("s-1-sub-2", "bench"),
                    ("s-1-sub-3", "bench"),
                    // A child this runner knows and will not stop - see `kill`.
                    ("s-1-sub-4", "settled"),
                ]
                .into_iter()
                .map(|(h, s)| ChildName {
                    handle: h.into(),
                    slug: Some(s.into()),
                    own: true,
                    lost: None,
                })
                .collect()
            }
            fn kill(&self, handle: &str) -> Result<String, String> {
                if handle == "s-1-sub-4" {
                    return Err(format!(
                        "nothing is running `{handle}`: its turn has ended, so there is nothing \
                         to stop"
                    ));
                }
                if !self.children().iter().any(|c| c.handle == handle) {
                    return Err(format!("no subagent `{handle}` in this session"));
                }
                self.0.lock().expect("recorded").push(handle.to_string());
                Ok(format!("stopped `{handle}`"))
            }
        }

        let runner = std::sync::Arc::new(Named(Default::default()));
        let kill = super::JobKill::with_tasks(runner.clone());

        let stopped = kill
            .route_subagent("fix-login", &[], Actor::Session)
            .expect("a child's name is the child's");
        assert!(
            stopped.payload.contains("stopped `s-1-sub-1`"),
            "{}",
            stopped.payload
        );
        let refused = kill
            .route_subagent("bench", &[], Actor::Session)
            .expect("a shared name is refused here");
        assert!(
            matches!(refused.outcome, ToolOutcome::Failed { .. }),
            "{:?}",
            refused.outcome
        );
        assert!(
            refused.payload.contains("bench · s-1-sub-2")
                && refused.payload.contains("bench · s-1-sub-3"),
            "{}",
            refused.payload
        );
        // A name no child carries goes on to the host's jobs.
        assert!(
            kill.route_subagent("release-build", &[], Actor::Session)
                .is_none()
        );
        // A handle this runner knows, refused, is the refusal - not the host's job table.
        // `job_kill` on a child whose record was never written answered
        // *"this session has started 0 jobs"*, about a child `task_result` was listing.
        let refused_handle = kill
            .route_subagent("s-1-sub-4", &[], Actor::Session)
            .expect("a child's own handle is answered here, whatever the answer is");
        assert!(
            matches!(refused_handle.outcome, ToolOutcome::Failed { .. }),
            "{:?}",
            refused_handle.outcome
        );
        assert!(
            refused_handle
                .payload
                .contains("nothing is running `s-1-sub-4`"),
            "{}",
            refused_handle.payload
        );
        // A name a child and a job of this session share names neither.
        let both = kill
            .route_subagent(
                "fix-login",
                &[view("j7", Some("fix-login"))],
                Actor::Session,
            )
            .expect("a name a job shares is refused here");
        assert!(
            both.payload.contains("fix-login · j7")
                && both.payload.contains("fix-login · s-1-sub-1"),
            "{}",
            both.payload
        );
        assert_eq!(
            runner.0.lock().expect("recorded").as_slice(),
            ["s-1-sub-1".to_string()],
            "the name reached the runner as its handle, and the shared name reached nothing"
        );
    }

    /// `job_extend` is the way out of the harness's own clock, and its description says which
    /// clock that is and what the caller gets: a hard limit, not a liveness hint.
    #[test]
    fn the_extend_description_names_the_dead_check_and_the_hard_limit() {
        let s = JobExtend.schema();
        assert_eq!(s.access, Access::Exec, "it decides when work is stopped");
        assert!(
            s.description.contains("NO deadline of its own"),
            "{}",
            s.description
        );
        assert!(
            s.description.contains("job_dead_after_seconds"),
            "{}",
            s.description
        );
        assert!(
            s.description.contains("output is partial"),
            "{}",
            s.description
        );
        assert_eq!(crate::schema::lint_description(&s.description), vec![]);
        // The two numbers a caller needs, with the ceiling said where it is chosen.
        assert_eq!(MAX_EXTEND, Duration::from_secs(7 * 24 * 3600));
        assert_eq!(DEFAULT_EXTEND, Duration::from_secs(3600));
        let deadline = &s.parameters["properties"]["deadline"];
        assert!(
            deadline["description"]
                .as_str()
                .is_some_and(|d| d.contains("3600") && d.contains("604800")),
            "{deadline}"
        );
    }

    /// A fake cgroup and a fake `/proc`: 75 pids, one the leader, a cap the job lives at, and the
    /// two totals a second reading can subtract. [`Holding::read_in`] takes the process table's
    /// root because a shell inside the sandbox cannot read the real one.
    struct FakeCgroup {
        root: std::path::PathBuf,
        cgroup: std::path::PathBuf,
        proc_root: std::path::PathBuf,
        leader: u32,
    }

    const CAP: u64 = 32 << 30;

    impl FakeCgroup {
        /// The brief's live case: 73 `v3rpc.test` fuzz workers under one `go` under one `timeout`.
        fn new(tag: &str) -> FakeCgroup {
            let root =
                std::env::temp_dir().join(format!("letibot-job-row-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let cgroup = root.join("cgroup");
            let proc_root = root.join("proc");
            std::fs::create_dir_all(&cgroup).expect("the fixture's cgroup");
            let mut pids: Vec<u32> = Vec::new();
            let mut pid = 40_000u32;
            for (name, n) in [("v3rpc.test", 73), ("go", 1), ("timeout", 1)] {
                for _ in 0..n {
                    let dir = proc_root.join(pid.to_string());
                    std::fs::create_dir_all(&dir).expect("a fake process");
                    std::fs::write(dir.join("comm"), format!("{name}\n")).expect("comm");
                    pids.push(pid);
                    pid += 1;
                }
            }
            let leader = *pids.last().expect("a leader");
            let procs: String = pids.iter().map(|p| format!("{p}\n")).collect();
            std::fs::write(cgroup.join("cgroup.procs"), procs).expect("cgroup.procs");
            std::fs::write(cgroup.join("cgroup.events"), "populated 1\n").expect("events");
            std::fs::write(cgroup.join("memory.max"), format!("{CAP}\n")).expect("memory.max");
            std::fs::write(cgroup.join("memory.peak"), format!("{CAP}\n")).expect("peak");
            std::fs::write(cgroup.join("memory.current"), format!("{}\n", 17 << 30))
                .expect("current");
            std::fs::write(cgroup.join("memory.events"), "low 0\noom 33\noom_kill 0\n")
                .expect("memory.events");
            std::fs::write(cgroup.join("cpu.stat"), "usage_usec 1000\n").expect("cpu.stat");
            FakeCgroup {
                root,
                cgroup,
                proc_root,
                leader,
            }
        }

        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.cgroup.join(name), text).expect(name);
        }
    }

    impl Drop for FakeCgroup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The row a listing shows for a running job: its cgroup's processes, what it holds against
    /// its cap, and the kills at that cap and how recently they moved. Never the word KILLED, which
    /// belongs to a job that ended, or a working job reads as one to retire.
    #[test]
    fn a_running_jobs_row_counts_its_processes_its_memory_and_its_kills_and_never_says_killed() {
        use crate::exec::{Holding, JobState, MemoryCap, MemoryUse};
        let fake = FakeCgroup::new("running");
        let first = Holding::read_in(&fake.cgroup, &fake.proc_root, fake.leader, None);
        assert_eq!(first.processes, 75);
        assert!(first.leader_alive, "the fixture's leader is a process");
        // Nothing has been read twice yet, so there is no OOM recency to report: the count says
        // how many, never when.
        assert_eq!(first.oom_since, None);

        // Between the two listings the kernel killed 591 processes and the cgroup burned a third
        // of a second of CPU. Both are totals; only a second reading makes them an interval.
        fake.write("memory.events", "low 0\noom 33\noom_kill 591\n");
        fake.write("cpu.stat", "usage_usec 401000\n");
        std::thread::sleep(Duration::from_millis(1100));
        let second = Holding::read_in(&fake.cgroup, &fake.proc_root, fake.leader, Some(&first));
        let since = second.oom_since.expect("a kill that moved has an age");
        assert!(since >= Duration::from_secs(1), "{since:?}");
        let cpu = second.cpu.expect("two readings make a rate");
        assert!(cpu.used >= Duration::from_micros(400_000), "{cpu:?}");
        assert!(cpu.busy(), "0.4s over a 1.1s interval is not idle: {cpu:?}");

        let mut job = view("j86454", Some("native-leg-to-rule2"));
        job.state = JobState::Running;
        job.pid = fake.leader;
        job.elapsed = Duration::from_secs(365 * 60 + 45);
        job.memory_cap = MemoryCap::Capped(CAP);
        job.memory = Some(MemoryUse {
            cap: Some(CAP),
            current: 17 << 30,
            peak: CAP,
            oom_kills: 591,
        });
        job.holding = Some(second);
        let row = job_row(&job);

        assert!(
            row.contains("cgroup:  75 processes — 73 v3rpc.test, 1 go, 1 timeout"),
            "the count and what they are: {row}"
        );
        assert!(row.contains("17 GiB now"), "what it holds: {row}");
        assert!(row.contains("peak 32 GiB of a 32 GiB cap"), "{row}");
        assert!(
            row.contains("591 processes killed at the cap, last ") && row.contains(" ago"),
            "the count and when it last moved: {row}"
        );
        assert!(row.contains("cpu:     busy"), "{row}");
        assert!(
            !row.contains("KILLED"),
            "a job with 75 live processes was reported as killed: {row}"
        );
        assert!(
            row.contains("[running]") && row.contains("a host pid"),
            "the state and the pid nobody's shell can see: {row}"
        );
    }

    /// What is the same for every row of a listing is said once: the pid caveat is the
    /// listing's, and a memory clause an earlier row spelled is referred to, not repeated.
    #[test]
    fn a_listing_says_what_every_row_shares_once() {
        let uncapped = crate::exec::MemoryCap::Uncapped {
            asked: 64 << 20,
            why: "this daemon shares its cgroup".into(),
        };
        let mut said = std::collections::HashSet::new();
        let mut rows = String::new();
        for id in ["j1", "j2", "j3"] {
            let mut job = view(id, None);
            job.memory_cap = uncapped.clone();
            rows.push_str(&job_row_said(&job, &mut said, None));
        }
        assert_eq!(rows.matches("shares its cgroup").count(), 1, "{rows}");
        assert_eq!(rows.matches("as the row above says").count(), 2, "{rows}");
        assert!(!rows.contains("PID namespace"), "{rows}");
        assert_eq!(rows.matches("a host pid").count(), 3, "{rows}");
    }

    /// A dead leader over a cgroup that is not empty is a job whose shell went and whose work did
    /// not: the state says both, and the count is what says the job is still running.
    #[test]
    fn a_dead_leader_over_a_populated_cgroup_is_still_running() {
        use crate::exec::{Holding, JobState};
        let fake = FakeCgroup::new("leader");
        let holding = Holding::read_in(&fake.cgroup, &fake.proc_root, 999_999, None);
        assert!(!holding.leader_alive, "the fixture has no process 999999");
        let mut job = view("j1", None);
        job.state = JobState::Running;
        job.holding = Some(holding);
        let row = job_row(&job);
        assert!(
            row.contains("[running (leader gone, 75 processes still in it)]"),
            "{row}"
        );
    }

    /// Silence is a warning, not a verdict: a running job that has written nothing for half an
    /// hour says so beside the processes and the CPU that answer whether it is working, and a job
    /// that ended is never warned about.
    #[test]
    fn a_running_job_silent_for_half_an_hour_says_so_and_a_short_one_does_not() {
        use crate::exec::JobState;
        let mut job = view("j9", None);
        job.state = JobState::Running;
        job.elapsed = Duration::from_secs(45 * 60);
        job.since_last_output = Some(Duration::from_secs(31 * 60));
        let row = job_row(&job);
        assert!(row.contains("warning: nothing written for 31m00s"), "{row}");
        assert!(
            row.contains("read the `cgroup` and `cpu` lines"),
            "a warning that does not say what to read instead: {row}"
        );

        // A build that has been quiet for five minutes is ordinary work, not news.
        job.since_last_output = Some(Duration::from_secs(5 * 60));
        let quick = job_row(&job);
        assert!(!quick.contains("warning:"), "{quick}");

        // A job that never wrote: the time it has been running is the one that counts.
        job.since_last_output = None;
        let never = job_row(&job);
        assert!(
            never.contains("warning: nothing written in the 45m00s it has been running"),
            "{never}"
        );

        // And an ending is not silence: what it wrote is what it wrote.
        job.state = JobState::Exited { code: 0 };
        let ended = job_row(&job);
        assert!(!ended.contains("warning:"), "{ended}");
    }

    /// The listing's own words about pids, which is the half that stops a model reaching for
    /// `ps`: the sentence is in the tool's description and once in a listing with a running job,
    /// whose rows mark the pid as the host's.
    #[test]
    fn the_description_and_the_listing_both_say_your_shell_cannot_see_these_pids() {
        let s = JobList::default().schema();
        assert!(
            s.description.contains("own PID namespace"),
            "{}",
            s.description
        );
        assert!(
            s.description.contains("`ps` and `kill` prove nothing"),
            "{}",
            s.description
        );
        assert!(
            PID_CAVEAT.contains("which your shell cannot see (it has its own PID namespace)"),
            "{PID_CAVEAT}"
        );
        let row = job_row(&view("j1", None));
        assert!(row.contains("a host pid"), "{row}");
    }
}
