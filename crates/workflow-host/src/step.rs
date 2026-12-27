//! One step in a process of its own, so it ends properly when the driver does not live to see it.
//! Its directory is the whole conversation: `spec.json` in, `claim.json` when a runner has taken
//! it, `command.json` for the command's process, `result.json` when it ended.

use std::fs::File;
use std::io::{ErrorKind as Io, Read, Seek, SeekFrom};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use letibot_workflow::{CommandResult, CommandSpec, ErrorKind, Outcome, StepError};
use serde::{Deserialize, Serialize};

use crate::{Proc, read_json, write_atomic, write_json};

/// How much of a command's output travels in the journal and in every later call of the guest.
pub const STDOUT_MAX: usize = 64 * 1024;
const STDERR_TAIL: u64 = 4 * 1024;
/// Between the SIGTERM at the deadline and the SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    pub key: String,
    pub command: CommandSpec,
    pub folder: String,
}

/// What a step's directory says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    /// No runner has taken it: the command has not started.
    Unclaimed,
    /// It is running, under the command's process once that is known.
    Running(Option<Proc>),
    Ended(Outcome),
    /// It was taken, nothing of it is running, and it left no result.
    Lost,
}

pub fn prepare(dir: &Path, spec: &Spec) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    write_json(&dir.join("spec.json"), spec)
}

pub fn look(dir: &Path) -> Seen {
    let result = || read_json::<Outcome>(&dir.join("result.json")).ok();
    if let Some(outcome) = result() {
        return Seen::Ended(outcome);
    }
    let Ok(runner) = read_json::<Proc>(&dir.join("claim.json")) else {
        return Seen::Unclaimed;
    };
    let command = read_json::<Proc>(&dir.join("command.json")).ok();
    if runner.alive() {
        return Seen::Running(command);
    }
    // It may have written its result and gone between the two reads above.
    if let Some(outcome) = result() {
        return Seen::Ended(outcome);
    }
    match command {
        Some(c) if c.alive() => Seen::Running(Some(c)),
        _ => Seen::Lost,
    }
}

/// The runner's whole life: take the step, run it, leave the result. A step another runner has
/// taken is left to it.
pub fn exec(dir: &Path) -> Result<(), String> {
    let spec: Spec = read_json(&dir.join("spec.json"))?;
    if !claim(dir)? {
        return Ok(());
    }
    let outcome =
        run(dir, &spec).unwrap_or_else(|(error, why)| Outcome::Error(StepError { error, why }));
    write_json(&dir.join("result.json"), &outcome)
}

/// Take the step, for one runner only. A hard link is an exclusive create of a file that already
/// has its content, so no reader sees a claim without a name on it.
fn claim(dir: &Path) -> Result<bool, String> {
    let mine = dir.join(format!("claim-{}", std::process::id()));
    write_json(&mine, &Proc::me())?;
    let taken = std::fs::hard_link(&mine, dir.join("claim.json"));
    let _ = std::fs::remove_file(&mine);
    match taken {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == Io::AlreadyExists => Ok(false),
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

fn run(dir: &Path, spec: &Spec) -> Result<Outcome, (ErrorKind, String)> {
    let failed = |why: String| (ErrorKind::Failed, why);
    let c = &spec.command;
    let folder = PathBuf::from(&spec.folder).join(c.cwd.as_deref().unwrap_or(""));
    if !folder.is_dir() {
        return Err(failed(format!("no folder {}", folder.display())));
    }
    let (program, args) = c
        .argv
        .split_first()
        .ok_or_else(|| failed("the command names no program".into()))?;
    let output = |name: &str| {
        let path = dir.join(name);
        File::create(&path).map_err(|e| failed(format!("{}: {e}", path.display())))
    };
    let started = Instant::now();
    let mut child = Command::new(program)
        .args(args)
        .current_dir(&folder)
        .stdin(Stdio::null())
        .stdout(output("stdout")?)
        .stderr(output("stderr")?)
        .process_group(0)
        .spawn()
        .map_err(|e| failed(format!("starting `{program}`: {e}")))?;
    let process = Proc::of(child.id());
    let _ = serde_json::to_vec(&process).map(|b| write_atomic(&dir.join("command.json"), &b));
    let deadline = Duration::from_secs(c.deadline_s.into());
    let mut signalled: Option<Instant> = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err((ErrorKind::UnknownOutcome, format!("waiting for it: {e}"))),
        }
        match signalled {
            None if started.elapsed() >= deadline => {
                signal(process.pid, libc::SIGTERM);
                signalled = Some(Instant::now());
            }
            Some(at) if at.elapsed() >= KILL_GRACE => signal(process.pid, libc::SIGKILL),
            _ => {}
        }
        std::thread::sleep(POLL);
    };
    if signalled.is_some() {
        // What it left in its group goes too; the group's leader is already reaped.
        signal(process.pid, libc::SIGKILL);
        return Err((
            ErrorKind::Deadline,
            format!("`{}` ran for {} s", c.argv.join(" "), c.deadline_s),
        ));
    }
    let (stdout, truncated) = head(&dir.join("stdout"));
    Ok(Outcome::Command(CommandResult {
        exit: status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        stdout,
        truncated,
        stderr_tail: tail(&dir.join("stderr")),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }))
}

fn signal(group: u32, sig: libc::c_int) {
    // SAFETY: a plain syscall on the group this runner made; a group that is gone answers ESRCH.
    unsafe {
        libc::killpg(group as libc::pid_t, sig);
    }
}

fn head(path: &Path) -> (String, bool) {
    let mut bytes = Vec::new();
    if let Ok(f) = File::open(path) {
        let _ = f.take(STDOUT_MAX as u64 + 1).read_to_end(&mut bytes);
    }
    let truncated = bytes.len() > STDOUT_MAX;
    bytes.truncate(STDOUT_MAX);
    (String::from_utf8_lossy(&bytes).into_owned(), truncated)
}

fn tail(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(mut f) = File::open(path) {
        let len = f.metadata().map_or(0, |m| m.len());
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(STDERR_TAIL)));
        let _ = f.read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
