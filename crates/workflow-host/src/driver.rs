//! The driver: call the guest with the history, journal what it asks for, run it, journal how it
//! ended, call again. Everything it knows is in the journal, so another process can take over
//! between any two lines of it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use letibot_plugins::Module;
use letibot_workflow::{
    ErrorKind, GUEST_MAX, HOOK, Outcome, RunInput, RunOutput, Scheduled, Step, StepError, V,
};
use serde_json::Value;

use crate::Proc;
use crate::board::Board;
use crate::journal::{Ended, Entry};
use crate::progress::Progress;
use crate::run::Run;
use crate::step::{self, Seen};

/// Commands running at once in one run; the rest of what the guest asked for waits its turn.
pub const LIVE_MAX: usize = 8;
/// Attempts of an idempotent step before its outcome is called unknown.
pub const ATTEMPTS_MAX: u32 = 3;
const TICK: Duration = Duration::from_millis(50);

/// How a call of [`drive`] ended.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    Done(Value),
    Failed(String),
    /// The run has no end yet and cannot go on by itself.
    Parked(String),
}

/// Starts the process that does one step.
pub trait Runner {
    fn start(&mut self, dir: &Path) -> Result<(), String>;
    /// Whether the process started for `dir` is still there.
    fn up(&mut self, dir: &Path) -> bool;
}

/// Runs `<this program> <args> <step dir>` in a process group of its own, so a ctrl-c that ends the
/// driver leaves the step to finish.
pub struct ProcessRunner {
    args: Vec<String>,
    children: HashMap<PathBuf, Child>,
}

impl ProcessRunner {
    pub fn new(args: Vec<String>) -> ProcessRunner {
        ProcessRunner {
            args,
            children: HashMap::new(),
        }
    }

    /// This program, also after an install replaced its file: on Linux the kernel's own link still
    /// names the image that is running.
    fn program() -> Result<PathBuf, String> {
        if cfg!(target_os = "linux") {
            return Ok("/proc/self/exe".into());
        }
        std::env::current_exe().map_err(|e| format!("this program's own path: {e}"))
    }
}

impl Runner for ProcessRunner {
    fn start(&mut self, dir: &Path) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        let path = dir.join("runner.log");
        let log = std::fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let child = Command::new(Self::program()?)
            // The multicall reads its role from this name, and `exe` is none of them.
            .arg0("letibot-multi")
            .args(&self.args)
            .arg(dir)
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(err)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("starting the step's runner: {e}"))?;
        self.children.insert(dir.to_path_buf(), child);
        Ok(())
    }

    fn up(&mut self, dir: &Path) -> bool {
        self.children
            .get_mut(dir)
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}

/// What the guest made of its history.
enum Said {
    Output(RunOutput),
    /// The guest could not be asked; a later build may be able to.
    Stuck(String),
}

/// Drive `run` to its end, or to where it cannot go on. `say` gets a line per thing that happened.
/// An `Err` is a journal that could not be written: nothing after it was done.
pub fn drive(
    run: &mut Run,
    module: &dyn Module,
    runner: &mut dyn Runner,
    board: &dyn Board,
    progress: &dyn Progress,
    say: &mut dyn FnMut(&str),
) -> Result<End, String> {
    Driver {
        run,
        module,
        runner,
        board,
        progress,
        say,
        started: HashSet::new(),
        processes: HashMap::new(),
        board_said: false,
    }
    .drive()
}

struct Driver<'a> {
    run: &'a mut Run,
    module: &'a dyn Module,
    runner: &'a mut dyn Runner,
    board: &'a dyn Board,
    progress: &'a dyn Progress,
    say: &'a mut dyn FnMut(&str),
    /// Step directories this process started a runner for.
    started: HashSet<PathBuf>,
    /// The process of each running command, for the board.
    processes: HashMap<String, Proc>,
    board_said: bool,
}

impl Driver<'_> {
    fn drive(&mut self) -> Result<End, String> {
        if let Some(ended) = self.run.state.ended.clone() {
            // Drawn again, because the process that ended it may have died before it drew it.
            self.draw();
            return Ok(end_of(ended));
        }
        loop {
            let output = match self.ask() {
                Said::Output(output) => output,
                Said::Stuck(why) => return self.park(why),
            };
            match output {
                RunOutput::Pending { steps } => {
                    let had = self.run.state.history.len();
                    if let Some(why) = self.admit(steps)? {
                        return self.park(why);
                    }
                    if self.run.state.history.len() > had {
                        continue;
                    }
                    if self.open().is_empty() {
                        let why = "the workflow waits, and has asked for nothing".to_string();
                        return self.end(Ended::Failed { why });
                    }
                    self.wait()?;
                }
                RunOutput::Done { result } => return self.end(Ended::Done { result }),
                RunOutput::Failed { why } => return self.end(Ended::Failed { why }),
                RunOutput::Diverged { why } => return self.park(why),
            }
        }
    }

    /// Call the guest with everything that has happened.
    fn ask(&self) -> Said {
        let state = &self.run.state;
        let failed = |why: String| Said::Output(RunOutput::Failed { why });
        let input = serde_json::to_string(&RunInput {
            v: V,
            run: state.started.run.clone(),
            workflow: state.started.workflow.clone(),
            args: state.started.args.clone(),
            history: state.history.clone(),
        });
        let input = match input {
            Ok(input) => input,
            Err(e) => return failed(format!("the history is not JSON: {e}")),
        };
        if input.len() > GUEST_MAX {
            return Said::Stuck(format!(
                "its history is {} KiB and a module takes {} KiB",
                input.len() >> 10,
                GUEST_MAX >> 10
            ));
        }
        match self.module.call(HOOK, &input) {
            Ok(Some(answer)) => match serde_json::from_str(&answer) {
                Ok(output) => Said::Output(output),
                Err(e) => failed(format!(
                    "the module's answer is not one this host reads: {e}"
                )),
            },
            Ok(None) => failed(format!(
                "the module gave no answer; one over {} KiB is dropped",
                GUEST_MAX >> 10
            )),
            Err(_)
                if self
                    .module
                    .budget()
                    .is_some_and(|b| self.module.fuel() >= b) =>
            {
                Said::Stuck("one replay of its history costs more fuel than a call has".into())
            }
            Err(why) => failed(format!("the module: {why}")),
        }
    }

    /// Journal the steps that are new, and refuse those outside the grant. `Some` is a replay that
    /// does not ask for what the journal says is running.
    fn admit(&mut self, steps: Vec<Scheduled>) -> Result<Option<String>, String> {
        for i in self.open() {
            let had = &self.run.state.steps[i].asked;
            if !steps.iter().any(|s| s.key == had.key) {
                return Ok(Some(format!(
                    "`{}` is running, and the replay did not ask for it",
                    had.key
                )));
            }
        }
        for asked in steps {
            if let Some(i) = self.run.state.step(&asked.key) {
                let had = &self.run.state.steps[i].asked.step;
                if had.digest() != asked.step.digest() {
                    return Ok(Some(format!(
                        "`{}` was `{}` and the replay asks for `{}`",
                        asked.key,
                        had.words(),
                        asked.step.words()
                    )));
                }
                continue;
            }
            let refusal = self.run.manifest.grant.refusal(&asked.step);
            let key = asked.key.clone();
            (self.say)(&format!("{key}: {}", asked.step.words()));
            self.run.record(Entry::Scheduled(asked))?;
            if let Some(why) = refusal {
                self.settle(key, error(ErrorKind::Refused, why))?;
            }
        }
        self.draw();
        Ok(None)
    }

    /// The steps with no outcome yet.
    fn open(&self) -> Vec<usize> {
        let steps = &self.run.state.steps;
        (0..steps.len())
            .filter(|i| steps[*i].outcome.is_none())
            .collect()
    }

    /// Wait until at least one step has ended.
    fn wait(&mut self) -> Result<(), String> {
        loop {
            let (mut ended, mut moved) = (false, false);
            for i in self.open().into_iter().take(LIVE_MAX) {
                let key = self.run.state.steps[i].asked.key.clone();
                let known = self.processes.len();
                if let Some(outcome) = self.look(i)? {
                    self.settle(key, outcome)?;
                    ended = true;
                }
                moved |= self.processes.len() != known;
            }
            if ended || moved {
                self.draw();
            }
            if ended {
                return Ok(());
            }
            std::thread::sleep(TICK);
        }
    }

    /// Where one open step stands, moved on when nothing is running it.
    fn look(&mut self, i: usize) -> Result<Option<Outcome>, String> {
        let step = &self.run.state.steps[i];
        let (key, attempts) = (step.asked.key.clone(), step.attempts);
        if attempts == 0 {
            return self.dispatch(i, 1);
        }
        let dir = self.run.step_dir(i, attempts);
        // Asked before the directory is read: a runner that is gone has written all it will.
        let up = self.runner.up(&dir);
        match step::look(&dir) {
            Seen::Ended(outcome) => Ok(Some(outcome)),
            Seen::Running(process) => {
                if let Some(p) = process {
                    self.processes.insert(key, p);
                }
                Ok(None)
            }
            Seen::Unclaimed if up => Ok(None),
            Seen::Unclaimed if self.started.contains(&dir) => Ok(Some(error(
                ErrorKind::Failed,
                format!("its runner ended before it began; see {}", dir.display()),
            ))),
            // Journaled by a driver that died before its runner took the step.
            Seen::Unclaimed => self.start(&dir),
            Seen::Lost => {
                // Only a command the guest called idempotent starts again. A session that lost its
                // runner may have answered already: it is in the store, and a second one would do
                // the work twice and cost twice.
                let again =
                    matches!(&self.run.state.steps[i].asked.step, Step::Command(c) if c.idempotent);
                if again && attempts < ATTEMPTS_MAX {
                    return self.dispatch(i, attempts + 1);
                }
                Ok(Some(error(
                    ErrorKind::UnknownOutcome,
                    format!(
                        "its runner is gone and left no result; it may have done its work. See {}",
                        dir.display()
                    ),
                )))
            }
        }
    }

    fn dispatch(&mut self, i: usize, attempt: u32) -> Result<Option<Outcome>, String> {
        let asked = self.run.state.steps[i].asked.clone();
        let dir = self.run.step_dir(i, attempt);
        let spec = step::Spec {
            key: asked.key.clone(),
            step: asked.step,
            folder: self.run.state.started.folder.clone(),
        };
        if let Err(why) = step::prepare(&dir, &spec) {
            return Ok(Some(error(ErrorKind::Failed, why)));
        }
        self.run.record(Entry::Dispatched {
            key: asked.key,
            attempt,
        })?;
        self.start(&dir)
    }

    fn start(&mut self, dir: &Path) -> Result<Option<Outcome>, String> {
        self.started.insert(dir.to_path_buf());
        Ok(self
            .runner
            .start(dir)
            .err()
            .map(|why| error(ErrorKind::Failed, why)))
    }

    fn settle(&mut self, key: String, outcome: Outcome) -> Result<(), String> {
        (self.say)(&format!("{key}: {}", words(&outcome)));
        self.processes.remove(&key);
        self.run.record(Entry::Outcome { key, outcome })
    }

    /// The guest has its answer; the run ends when what it started has ended too. What had not
    /// started yet does not start.
    fn end(&mut self, ended: Ended) -> Result<End, String> {
        for i in self.open() {
            if self.run.state.steps[i].attempts == 0 {
                let key = self.run.state.steps[i].asked.key.clone();
                let why = "not started: the workflow had ended".to_string();
                self.settle(key, error(ErrorKind::Failed, why))?;
            }
        }
        while !self.open().is_empty() {
            self.wait()?;
        }
        self.run.record(Entry::Ended(ended.clone()))?;
        self.draw();
        Ok(end_of(ended))
    }

    fn park(&mut self, why: String) -> Result<End, String> {
        self.run.record(Entry::Parked { why: why.clone() })?;
        self.draw();
        Ok(End::Parked(why))
    }

    /// The board and the run's own progress file are pictures of the journal: a run goes on without
    /// either, and says so once.
    fn draw(&mut self) {
        let drawn = self.board.draw(&self.run.state, &self.processes);
        if let Err(why) = drawn
            && !self.board_said
        {
            self.board_said = true;
            (self.say)(&format!("the board was not written: {why}"));
        }
        self.progress.write(&self.run.state);
    }
}

fn end_of(ended: Ended) -> End {
    match ended {
        Ended::Done { result } => End::Done(result),
        Ended::Failed { why } => End::Failed(why),
    }
}

fn error(error: ErrorKind, why: String) -> Outcome {
    Outcome::Error(StepError { error, why })
}

/// An outcome in a few words.
pub fn words(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Command(r) => format!("exit {} after {} ms", r.exit, r.elapsed_ms),
        Outcome::Session(r) => format!("answered after {} ms", r.elapsed_ms),
        Outcome::Error(e) => format!("{}: {}", e.error.words(), e.why),
    }
}
