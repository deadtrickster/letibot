//! A daemon whose executable now holds another build re-executes itself onto it when idle: the
//! same pid, scope and command line, the sessions it held reopened from the store as a restart
//! reopens them (`--session` and `--also-session`). `[daemon] reexec_on_update = "never"` keeps
//! the old build running until something stops it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// `[daemon] reexec_on_update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Policy {
    /// Re-execute at the first idle moment after the file changes build.
    #[default]
    Idle,
    /// Keep running the build this daemon started on.
    Never,
}

impl Policy {
    pub fn parse(word: &str) -> Result<Policy, String> {
        match word {
            "idle" => Ok(Policy::Idle),
            "never" => Ok(Policy::Never),
            other => Err(format!(
                "`{other}` is not a reexec_on_update; it is \"idle\" or \"never\""
            )),
        }
    }
}

/// The box's `[daemon] reexec_on_update`, from the user's file (its last good copy when it does
/// not parse). A word this build does not know is refused by the file's own reader.
pub fn configured() -> Policy {
    let user = crate::leticode_config::load_user_keeping_last_good();
    match user.config.daemon.reexec_on_update.as_deref() {
        Some(word) => Policy::parse(word).unwrap_or_default(),
        None => Policy::Idle,
    }
}

/// The flag the new image is started with, naming the build it replaced.
pub const UPDATED_FROM: &str = "--updated-from";

/// The warning code of the line each reopened session gets.
pub const NOTICE: &str = "daemon_updated";

/// How long every session must have been quiet. Typing is not on the wire, so a head's last
/// prompt, answer or command is the closest sign that someone is mid-sentence.
pub fn quiet() -> Duration {
    std::env::var("LETIBOT_REEXEC_QUIET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(60))
}

/// How often the executable is looked at.
pub fn check_every() -> Duration {
    std::env::var("LETIBOT_REEXEC_CHECK_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(60))
}

/// The line a reopened session is told, and the sentence its heads are said goodbye with: one
/// fact, one wording ([`letibot_sessionlog::protocol::bye::updated`]).
pub fn notice(build: &str) -> String {
    letibot_sessionlog::protocol::bye::updated(build)
}

/// What the stopping daemon hands the exec: the file, the full argv and the build it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub exe: PathBuf,
    pub argv0: String,
    pub args: Vec<String>,
    pub build: String,
}

static PENDING: Mutex<Option<Plan>> = Mutex::new(None);

/// When this image started. A re-exec keeps the pid, so a session claim made by this pid before
/// it is the replaced image's, left behind, and not a live writer's.
static STARTED_MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// Whether a claim this pid made at `claimed_ms` belongs to an image before this one.
pub fn claimed_by_an_earlier_image(pid: u32, claimed_ms: u64) -> bool {
    pid == std::process::id() && STARTED_MS.get().is_some_and(|at| claimed_ms < *at)
}

/// The process's argv and the daemon's own tail of it, taken at start.
static ARGS: Mutex<Option<(Vec<String>, Vec<String>)>> = Mutex::new(None);

/// Taken by `cli::run`: `args` is the daemon's command line, the tail of this process's argv (the
/// `letibot` multicall puts a word of its own before it).
pub fn remember(args: &[String]) {
    // Only an image a re-exec started: any other process's pid is new to the store.
    if args.iter().any(|a| a == UPDATED_FROM) {
        let _ = STARTED_MS.set(letibot_sessionlog::registry::now_ms());
    }
    let argv: Vec<String> = std::env::args().collect();
    *ARGS.lock().unwrap_or_else(|e| e.into_inner()) = Some((argv, args.to_vec()));
}

/// The exec that reopens `sessions` (the first is the daemon's own) on the binary at `exe`, which
/// holds `build`. `None` for a one-shot run, a daemon that holds no session, or a process whose
/// argv was not taken.
pub fn plan(sessions: &[String], exe: &Path, build: &str) -> Option<Plan> {
    let (first, also) = sessions.split_first()?;
    let (argv, tail) = ARGS.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let head = argv.get(..argv.len().checked_sub(tail.len())?)?;
    let (argv0, prefix) = head.split_first()?;
    let mut args = prefix.to_vec();
    args.extend(self::argv(&tail, first, also, crate::exe_stamp::mine())?);
    Some(Plan {
        exe: exe.to_path_buf(),
        argv0: argv0.clone(),
        args,
        build: build.to_string(),
    })
}

/// Asked for by the daemon loop; carried out by [`exec_if_asked`] once everything is dropped.
pub fn ask(plan: Plan) {
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(plan);
}

pub fn asked() -> Option<Plan> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The command line of the next image: this one's, with the session flags replaced by the
/// sessions this daemon holds now and the build it replaces named. `None` for a one-shot run.
pub fn argv(args: &[String], first: &str, also: &[String], from: &str) -> Option<Vec<String>> {
    // Flags whose value is per-run: the sessions and the title are the store's now.
    const DROPPED: [&str; 4] = ["--session", "--also-session", "--title", UPDATED_FROM];
    let mut out = Vec::with_capacity(args.len() + 2 * also.len() + 4);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--prompt" || a == "--slash" {
            return None;
        }
        if DROPPED.contains(&a.as_str()) {
            it.next();
            continue;
        }
        out.push(a.clone());
    }
    out.extend(["--session".to_string(), first.to_string()]);
    for id in also.iter().filter(|id| id.as_str() != first) {
        out.extend(["--also-session".to_string(), id.clone()]);
    }
    out.extend([UPDATED_FROM.to_string(), from.to_string()]);
    Some(out)
}

/// Replace this process with the planned image. Returns only when the exec failed, with why.
pub fn exec_if_asked() -> Option<String> {
    use std::os::unix::process::CommandExt;
    let plan = asked()?;
    crate::start_record::say(format!(
        "re-exec: {} is build {}",
        plan.exe.display(),
        plan.build
    ));
    let err = std::process::Command::new(&plan.exe)
        .arg0(&plan.argv0)
        .args(&plan.args)
        .exec();
    let why = format!("re-exec of {} failed: {err}", plan.exe.display());
    crate::start_record::say(&why);
    Some(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn the_next_argv_names_the_held_sessions_and_keeps_every_other_flag() {
        let args = s(&[
            "--workspace",
            "/w",
            "--session",
            "s-old",
            "--also-session",
            "s-gone",
            "--title",
            "renamed since",
            "--mode",
            "writes-allowed",
            "--updated-from",
            "v0+aa",
            "--bash",
        ]);
        let next = argv(&args, "s-1", &s(&["s-1", "s-2"]), "v0+bb").expect("a daemon run");
        assert_eq!(
            next,
            s(&[
                "--workspace",
                "/w",
                "--mode",
                "writes-allowed",
                "--bash",
                "--session",
                "s-1",
                "--also-session",
                "s-2",
                "--updated-from",
                "v0+bb",
            ])
        );
        assert_eq!(argv(&s(&["--prompt", "hi"]), "s-1", &[], "v0+bb"), None);
    }

    #[test]
    fn the_policy_reads_two_words() {
        assert_eq!(Policy::parse("idle"), Ok(Policy::Idle));
        assert_eq!(Policy::parse("never"), Ok(Policy::Never));
        assert!(Policy::parse("always").is_err());
        assert_eq!(Policy::default(), Policy::Idle);
    }
}
