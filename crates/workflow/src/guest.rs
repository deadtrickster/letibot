//! The guest SDK: a workflow is an `async fn` over [`Ctx`], and [`answer`] replays it against the
//! history. Outcomes are fed one at a time in journal order with a poll after each, so whatever
//! finished first in the run finishes first in every replay.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{
    CommandResult, CommandSpec, Event, Outcome, RunInput, RunOutput, Scheduled, SessionResult,
    SessionSpec, Step, StepError, V,
};

/// The deadline of a command that names none.
pub const DEFAULT_DEADLINE_S: u32 = 3600;

/// The deadline of a session that names none. A session reads a tree and answers at its own pace,
/// and the step's deadline is the only clock it has - a round waiting on a held door is running.
pub const DEFAULT_SESSION_DEADLINE_S: u32 = 4 * 3600;

/// Why a workflow stopped short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A step the host could not bring to a result.
    Step { key: String, error: StepError },
    /// The workflow's own reason.
    Own(String),
}

impl Error {
    pub fn failed(why: impl Into<String>) -> Error {
        Error::Own(why.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Step { key, error } => {
                write!(f, "`{key}` {}: {}", error.error.words(), error.why)
            }
            Error::Own(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for Error {}

/// A command to ask for.
#[derive(Debug, Clone)]
pub struct Command(CommandSpec);

impl Command {
    pub fn new<I, S>(argv: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Command(CommandSpec {
            argv: argv.into_iter().map(Into::into).collect(),
            cwd: None,
            deadline_s: DEFAULT_DEADLINE_S,
            idempotent: false,
        })
    }

    pub fn dir(mut self, dir: impl Into<String>) -> Command {
        self.0.cwd = Some(dir.into());
        self
    }

    pub fn deadline_s(mut self, seconds: u32) -> Command {
        self.0.deadline_s = seconds;
        self
    }

    /// The host may run it again when it cannot tell how the first try ended.
    pub fn idempotent(mut self) -> Command {
        self.0.idempotent = true;
        self
    }
}

/// A command that ran, whatever it exited with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub key: String,
    pub result: CommandResult,
}

impl Ran {
    /// The result, or an error when it exited non-zero.
    pub fn ok(self) -> Result<Ran, Error> {
        if self.result.exit == 0 {
            return Ok(self);
        }
        let tail = self.result.stderr_tail.trim();
        Err(Error::Own(format!(
            "`{}` exited {}{}{tail}",
            self.key,
            self.result.exit,
            if tail.is_empty() { "" } else { ": " },
        )))
    }

    /// Its whole output, trimmed. Output the host cut short is an error, never a partial answer.
    pub fn text(self) -> Result<String, Error> {
        let ran = self.ok()?;
        if ran.result.truncated {
            return Err(Error::Own(format!(
                "`{}` wrote more than the host carries",
                ran.key
            )));
        }
        Ok(ran.result.stdout.trim().to_string())
    }

    pub fn json<T: DeserializeOwned>(self) -> Result<T, Error> {
        let key = self.key.clone();
        let text = self.text()?;
        serde_json::from_str(&text)
            .map_err(|e| Error::Own(format!("`{key}` did not answer the JSON expected: {e}")))
    }
}

/// A session to ask for: a brief, and the shape its final answer has to be in.
#[derive(Debug, Clone)]
pub struct Session(SessionSpec);

impl Session {
    pub fn new(prompt: impl Into<String>) -> Session {
        Session(SessionSpec {
            prompt: prompt.into(),
            schema: None,
            model: None,
            cwd: None,
            deadline_s: DEFAULT_SESSION_DEADLINE_S,
        })
    }

    /// The model to answer on. The grant may name the only ones this workflow may ask for.
    pub fn model(mut self, model: impl Into<String>) -> Session {
        self.0.model = Some(model.into());
        self
    }

    /// The shape the answer has to be in. The host checks it before the workflow sees the answer,
    /// so a session that answered the wrong shape is a step error, not a value to re-check.
    pub fn answer(mut self, schema: serde_json::Value) -> Session {
        self.0.schema = Some(schema);
        self
    }

    pub fn dir(mut self, dir: impl Into<String>) -> Session {
        self.0.cwd = Some(dir.into());
        self
    }

    pub fn deadline_s(mut self, seconds: u32) -> Session {
        self.0.deadline_s = seconds;
        self
    }
}

/// A session's final answer, already the shape the step asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    pub key: String,
    pub result: SessionResult,
}

impl Answered {
    /// The answer as the type the workflow asked for.
    pub fn json<T: DeserializeOwned>(self) -> Result<T, Error> {
        serde_json::from_value(self.result.answer).map_err(|e| {
            Error::Own(format!(
                "`{}` did not answer the type expected: {e}",
                self.key
            ))
        })
    }

    /// The answer as JSON text.
    pub fn text(&self) -> String {
        self.result.answer.to_string()
    }

    /// The session that answered, as its own summary named it.
    pub fn session(&self) -> &str {
        &self.result.session
    }

    /// What answered, when the run said.
    pub fn model(&self) -> &str {
        &self.result.model
    }
}

struct State {
    run: String,
    /// The digest of every request the history answers.
    known: BTreeMap<String, String>,
    /// Outcomes fed so far.
    arrived: BTreeMap<String, Outcome>,
    /// Every step asked for in this call, and what it came after.
    asked: BTreeMap<String, Vec<String>>,
    /// The asked steps the history does not answer.
    open: Vec<Scheduled>,
    /// The newest steps whose results the running branch has read: the next step's `after`.
    front: BTreeSet<String>,
    diverged: Option<String>,
}

impl State {
    /// The first difference is the one to name; the rest follow from it.
    fn diverge(&mut self, why: String) {
        if self.diverged.is_none() {
            self.diverged = Some(why);
        }
    }
}

/// The workflow's one way to ask for work.
#[derive(Clone)]
pub struct Ctx(Rc<RefCell<State>>);

impl Ctx {
    fn new(input: &RunInput) -> Ctx {
        Ctx(Rc::new(RefCell::new(State {
            run: input.run.clone(),
            known: input
                .history
                .iter()
                .map(|e| (e.key.clone(), e.digest.clone()))
                .collect(),
            arrived: BTreeMap::new(),
            asked: BTreeMap::new(),
            open: Vec::new(),
            front: BTreeSet::new(),
            diverged: None,
        })))
    }

    /// The run's id.
    pub fn run_id(&self) -> String {
        self.0.borrow().run.clone()
    }

    /// Ask for a command. It is asked for here, not at the `await`, so two calls before the first
    /// `await` run side by side.
    pub fn run(&self, label: impl Into<String>, command: Command) -> Running {
        let key = self.ask(label.into(), Step::Command(command.0));
        Running {
            ctx: self.clone(),
            key,
        }
    }

    /// Ask for a session. Like [`Ctx::run`], it is asked for here, so several calls before the
    /// first `await` run side by side.
    pub fn session(&self, label: impl Into<String>, session: Session) -> RunningSession {
        let key = self.ask(label.into(), Step::Session(session.0));
        RunningSession {
            ctx: self.clone(),
            key,
        }
    }

    /// Wait for every future, each a branch with edges of its own. All of them are waited for,
    /// also when one fails.
    pub fn all<F: Future>(&self, futures: impl IntoIterator<Item = F>) -> All<F> {
        let front = self.0.borrow().front.clone();
        All {
            ctx: self.clone(),
            branches: futures
                .into_iter()
                .map(|f| Branch {
                    future: Box::pin(f),
                    front: front.clone(),
                    output: None,
                })
                .collect(),
        }
    }

    fn ask(&self, label: String, step: Step) -> String {
        let mut state = self.0.borrow_mut();
        let s = &mut *state;
        let mut key = label.clone();
        let mut n = 1;
        while s.asked.contains_key(&key) {
            n += 1;
            key = format!("{label}#{n}");
        }
        let after: Vec<String> = s.front.iter().cloned().collect();
        s.asked.insert(key.clone(), after.clone());
        match s.known.get(&key) {
            None => s.open.push(Scheduled {
                key: key.clone(),
                label,
                after,
                step,
            }),
            Some(digest) if *digest != step.digest() => {
                s.diverge(format!(
                    "`{key}` is recorded with another request than the one asked for now: {}",
                    step.words()
                ));
            }
            Some(_) => {}
        }
        key
    }

    fn arrive(&self, event: &Event) {
        let mut s = self.0.borrow_mut();
        if !s.asked.contains_key(&event.key) {
            s.diverge(format!(
                "`{}` is recorded, and this replay had not asked for it when it ended",
                event.key
            ));
        }
        s.arrived.insert(event.key.clone(), event.outcome.clone());
    }

    /// Hand a step's outcome to the branch that awaited it, and move that branch's edges on.
    fn read(&self, key: &str) -> Option<Outcome> {
        let mut s = self.0.borrow_mut();
        let outcome = s.arrived.get(key).cloned()?;
        for before in s.asked.get(key).cloned().unwrap_or_default() {
            s.front.remove(&before);
        }
        s.front.insert(key.to_string());
        Some(outcome)
    }
}

/// A command asked for; its outcome is the `await`.
pub struct Running {
    ctx: Ctx,
    key: String,
}

impl Future for Running {
    type Output = Result<Ran, Error>;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        match self.ctx.read(&self.key) {
            None => Poll::Pending,
            Some(Outcome::Command(result)) => Poll::Ready(Ok(Ran {
                key: self.key.clone(),
                result,
            })),
            Some(Outcome::Error(error)) => Poll::Ready(Err(Error::Step {
                key: self.key.clone(),
                error,
            })),
            Some(Outcome::Session(_)) => Poll::Ready(Err(Error::Own(format!(
                "`{}` answered as a session, not a command",
                self.key
            )))),
        }
    }
}

struct Branch<F: Future> {
    future: Pin<Box<F>>,
    front: BTreeSet<String>,
    output: Option<F::Output>,
}

/// A session asked for; its answer is the `await`.
pub struct RunningSession {
    ctx: Ctx,
    key: String,
}

impl Future for RunningSession {
    type Output = Result<Answered, Error>;

    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Self::Output> {
        match self.ctx.read(&self.key) {
            None => Poll::Pending,
            Some(Outcome::Session(result)) => Poll::Ready(Ok(Answered {
                key: self.key.clone(),
                result,
            })),
            Some(Outcome::Error(error)) => Poll::Ready(Err(Error::Step {
                key: self.key.clone(),
                error,
            })),
            Some(Outcome::Command(_)) => Poll::Ready(Err(Error::Own(format!(
                "`{}` answered as a command, not a session",
                self.key
            )))),
        }
    }
}

/// [`Ctx::all`]'s future: the outputs in the order the futures were given.
pub struct All<F: Future> {
    ctx: Ctx,
    branches: Vec<Branch<F>>,
}

// Nothing in it is pinned in place: the futures are boxed and an output is only ever moved out.
impl<F: Future> Unpin for All<F> {}

impl<F: Future> Future for All<F> {
    type Output = Vec<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let ctx = self.ctx.clone();
        let swap = |front: &mut BTreeSet<String>| {
            std::mem::swap(&mut ctx.0.borrow_mut().front, front);
        };
        for b in self.branches.iter_mut().filter(|b| b.output.is_none()) {
            swap(&mut b.front);
            if let Poll::Ready(out) = b.future.as_mut().poll(cx) {
                b.output = Some(out);
            }
            swap(&mut b.front);
        }
        if self.branches.iter().any(|b| b.output.is_none()) {
            return Poll::Pending;
        }
        let branches = std::mem::take(&mut self.branches);
        if !branches.is_empty() {
            self.ctx.0.borrow_mut().front = branches
                .iter()
                .flat_map(|b| b.front.iter().cloned())
                .collect();
        }
        Poll::Ready(branches.into_iter().filter_map(|b| b.output).collect())
    }
}

/// Replay `workflow` against `input` and say where it stands.
pub fn drive<F, Fut, T>(input: &RunInput, workflow: F) -> RunOutput
where
    F: FnOnce(Ctx, Vec<String>) -> Fut,
    Fut: Future<Output = Result<T, Error>>,
    T: Serialize,
{
    if input.v != V {
        return RunOutput::Failed {
            why: format!(
                "the host speaks workflow contract {}, this module speaks {V}",
                input.v
            ),
        };
    }
    let ctx = Ctx::new(input);
    let mut future = Box::pin(workflow(ctx.clone(), input.args.clone()));
    let mut cx = Context::from_waker(Waker::noop());
    let mut history = input.history.iter();
    loop {
        let polled = future.as_mut().poll(&mut cx);
        if let Some(why) = ctx.0.borrow().diverged.clone() {
            return RunOutput::Diverged { why };
        }
        if let Poll::Ready(ended) = polled {
            return finish(&ctx, ended);
        }
        match history.next() {
            Some(event) => ctx.arrive(event),
            None => {
                return RunOutput::Pending {
                    steps: ctx.0.borrow().open.clone(),
                };
            }
        }
    }
}

fn finish<T: Serialize>(ctx: &Ctx, ended: Result<T, Error>) -> RunOutput {
    let result = match ended {
        Ok(result) => result,
        Err(e) => return RunOutput::Failed { why: e.to_string() },
    };
    // A step asked for and dropped would never be known to have worked.
    if let Some(step) = ctx.0.borrow().open.first() {
        return RunOutput::Failed {
            why: format!("the workflow returned without waiting for `{}`", step.key),
        };
    }
    match serde_json::to_value(result) {
        Ok(result) => RunOutput::Done { result },
        Err(e) => RunOutput::Failed {
            why: format!("the workflow's result is not JSON: {e}"),
        },
    }
}

/// [`drive`] over the wire: the input document in, the output document out.
pub fn answer<F, Fut, T>(input: &[u8], workflow: F) -> String
where
    F: FnOnce(Ctx, Vec<String>) -> Fut,
    Fut: Future<Output = Result<T, Error>>,
    T: Serialize,
{
    let out = match serde_json::from_slice::<RunInput>(input) {
        Ok(input) => drive(&input, workflow),
        Err(e) => RunOutput::Failed {
            why: format!("the host's input did not parse: {e}"),
        },
    };
    serde_json::to_string(&out).unwrap_or_default()
}

/// Export an `async fn(Ctx, Vec<String>) -> Result<impl Serialize, Error>` as this module's
/// workflow. The guest crate depends on `letibot-guest-abi` itself, which holds the module's memory.
#[macro_export]
macro_rules! export_workflow {
    ($workflow:path) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn workflow_run(ptr: i32, len: i32) -> i32 {
            letibot_guest_abi::hook(ptr, len, |input| {
                Some($crate::guest::answer(input, $workflow))
            })
        }
    };
}

#[cfg(test)]
mod tests;
