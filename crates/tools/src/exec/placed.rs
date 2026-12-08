//! Process state of the machine a placed session's tools run on, asked of the placement's own
//! backend (R452) - the same door a `bash` call of this session goes through, so a host that
//! cannot be reached refuses by naming the host rather than answering from this box's `/proc`.
//! The local box keeps its `/proc` fast path: every helper here is for the session whose tools
//! run elsewhere, and the answers are that machine's, in the shape [`procs::ProcInfo`] already
//! carries.

use std::sync::Arc;
use std::time::Duration;

use super::monitor::Condition;
use super::procs::{self, KillRefused, ProcInfo, Signal};
use crate::backend::{Command, ExecBackend, Output};
use crate::exec::ProcessHost;

/// The columns the table is read in, in the order [`table`] parses them. The user column is the
/// machine's own filter - [`table`] asks the machine for its own user - and is dropped on the
/// parse; `etimes` becomes the age and, in the `start` field a local [`ProcInfo`] carries its
/// start time in, the half of the remote handle that survives pid reuse.
const COLUMNS: &str = "user=,pid=,ppid=,state=,etimes=,pcpu=,rss=,args=";

/// Seconds of slack on the pid-reuse comparison. A process's `etimes` only grows, so a pid whose
/// age has fallen by MORE than this has been reused and is not the process watched; the slack
/// absorbs the whole-second truncation `etimes` prints.
const REUSE_SLACK: u64 = 2;

/// One command on the placed machine, through the placement's backend: the same `run` a `bash`
/// call of this session goes through, confine and all. `Err` is the backend's own words - an
/// unreachable machine, a refused command - and every caller turns it into a refusal that names
/// the host. A non-zero exit is NOT an error here: `ps` answers a pid that is not there with one.
fn run(backend: &dyn ExecBackend, argv: Vec<String>) -> Result<Output, String> {
    backend
        .run(&Command {
            argv,
            cwd: String::new(),
            env: Vec::new(),
        })
        .map_err(|e| e.to_string())
}

/// The placed machine's process table: one round trip, and the machine filters to its own user
/// the way the local [`procs::all`] lists only this user's processes. `sh` carries the pipeline;
/// `id -un` is the machine's own word for the user this session's tools run as. Parity with the
/// local table: pid 1 and zombies are never rows, and the daemon of the DAEMON's box is not here
/// to exclude - it is on another machine.
pub fn table(backend: &dyn ExecBackend) -> Result<Vec<ProcInfo>, String> {
    let script = format!("ps -eo {COLUMNS} | awk -v u=\"$(id -un)\" '$1==u'");
    let out = run(backend, vec!["sh".into(), "-c".into(), script])?;
    let mut rows = parse(&out.stdout);
    rows.retain(|p| p.pid > 1 && p.state != 'Z');
    rows.sort_by_key(|p| p.pid);
    Ok(rows)
}

/// One process of the placed machine, zombie or not: the caller tells a zombie from the state
/// letter, as it does with a local [`procs::read`].
pub fn read(backend: &dyn ExecBackend, pid: u32) -> Result<Option<ProcInfo>, String> {
    let out = run(
        backend,
        vec![
            "ps".into(),
            "-p".into(),
            pid.to_string(),
            "-o".into(),
            COLUMNS.into(),
        ],
    )?;
    Ok(parse(&out.stdout).into_iter().next())
}

/// The (pid, `etimes`) pairs a `ps -p … -o pid=,etimes=` answers: the remote liveness reading,
/// one round trip for any number of pids.
pub fn parse_etimes(text: &[u8]) -> std::collections::HashMap<u32, u64> {
    String::from_utf8_lossy(text)
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let pid = f.next()?.parse().ok()?;
            let etimes = f.next()?.parse().ok()?;
            Some((pid, etimes))
        })
        .collect()
}

/// Which of these (pid, age in seconds as the machine counted it) are still the same
/// processes: ONE `ps -p` over all of them, so a `pkill` re-check or a watch poll over ten pids
/// is one round trip. A pid that is not there is gone; a pid whose age has fallen by more than
/// the slack has been reused, and is not the process watched - the remote answer to the local
/// (pid, start time) handle.
pub fn alive_many(backend: &dyn ExecBackend, handles: &[(u32, u64)]) -> Result<Vec<bool>, String> {
    if handles.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = handles.iter().map(|(p, _)| p.to_string()).collect();
    let out = run(
        backend,
        vec![
            "ps".into(),
            "-p".into(),
            ids.join(","),
            "-o".into(),
            "pid=,etimes=".into(),
        ],
    )?;
    let now = parse_etimes(&out.stdout);
    Ok(handles
        .iter()
        .map(|(pid, then)| {
            now.get(pid)
                .is_some_and(|n| n.saturating_add(REUSE_SLACK) >= *then)
        })
        .collect())
}

/// Send one signal to one pid of the placed machine, through the machine's own `kill`. The
/// caller re-checks the age first ([`alive_many`]); this sends. A pid that is not there
/// (`No such process`) is [`KillRefused::Gone`]; a machine that cannot be reached is an
/// [`KillRefused::Os`], never Gone - a signal that may have been sent is not "already gone".
pub fn kill(backend: &dyn ExecBackend, pid: u32, sig: Signal) -> Result<(), KillRefused> {
    if pid <= 1 {
        return Err(KillRefused::Self_);
    }
    let out = run(
        backend,
        vec!["kill".into(), format!("-{}", sig.number()), pid.to_string()],
    )
    .map_err(KillRefused::Os)?;
    if out.exit == 0 {
        return Ok(());
    }
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if said.to_ascii_lowercase().contains("no such process") {
        Err(KillRefused::Gone)
    } else {
        Err(KillRefused::Os(said.trim().to_string()))
    }
}

/// The rows of a `ps -eo {COLUMNS}` answer as [`ProcInfo`]s: the user column is the machine's
/// own filter and is dropped, `etimes` becomes the age (and the `start` half of the remote
/// handle), and `pcpu` - the machine's own lifetime CPU percentage, the same shape
/// [`ProcInfo::cpu_percent`] computes - is folded back into `cpu_ticks` so the table reads the
/// number the machine printed. A row that does not parse is dropped, not guessed at.
fn parse(text: &[u8]) -> Vec<ProcInfo> {
    String::from_utf8_lossy(text)
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let _user = f.next()?;
            let pid: u32 = f.next()?.parse().ok()?;
            let ppid: u32 = f.next()?.parse().ok()?;
            let state: char = f.next()?.chars().next()?;
            let etimes: u64 = f.next()?.parse().ok()?;
            let pcpu: f64 = f.next().and_then(|s| s.parse().ok()).unwrap_or(0.0);
            let rss: u64 = f.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let args: Vec<&str> = f.collect();
            Some(ProcInfo {
                pid,
                ppid,
                // The machine's own count of the process's age: the half of the remote handle
                // that survives pid reuse, where a local row carries `starttime`.
                start: etimes,
                comm: args.first().copied().unwrap_or("").to_string(),
                cmdline: args.join(" "),
                age: Duration::from_secs(etimes),
                state,
                // The machine's lifetime percentage, folded back into ticks so `cpu_percent()`
                // reads the number `ps` printed.
                cpu_ticks: (pcpu / 100.0 * etimes as f64 * procs::clock_ticks() as f64).round()
                    as u64,
                rss_kb: rss,
            })
        })
        .collect()
}

/// A monitor condition over processes of a PLACED machine (R452): every poll asks that
/// machine's own table through its [`ProcessHost`], and a poll that cannot reach the machine
/// keeps watching rather than firing - "all gone" on a host that did not answer would be a lie,
/// and the TTL is how a watch over a machine that never comes back ends. A failed poll is
/// silence rather than [`Condition::broke`]: one ssh hiccup must not end a watch over a machine
/// that will answer again.
pub struct PlacedProcessCondition {
    host: Arc<dyn ProcessHost>,
    /// (pid, age in whole seconds as that machine counted it at declaration) - the remote half
    /// of the (pid, start time) handle [`procs::ProcessCondition`] carries.
    handles: Vec<(u32, u64)>,
    what: String,
}

impl PlacedProcessCondition {
    /// Watch these, on the machine this host reaches. Empty is refused by the caller, as
    /// [`procs::ProcessCondition::over`] has it: a monitor over nothing would fire at once and
    /// read as news.
    pub fn over(
        host: Arc<dyn ProcessHost>,
        handles: Vec<(u32, u64)>,
        what: impl Into<String>,
    ) -> Arc<Self> {
        Arc::new(PlacedProcessCondition {
            host,
            handles,
            what: what.into(),
        })
    }
}

impl Condition for PlacedProcessCondition {
    fn met(&self) -> Option<String> {
        let ids: Vec<String> = self.handles.iter().map(|(p, _)| p.to_string()).collect();
        let argv = vec![
            "ps".to_string(),
            "-p".into(),
            ids.join(","),
            "-o".into(),
            "pid=,etimes=".into(),
        ];
        // A machine that did not answer: keep watching, as the type's doc says.
        let out = self.host.probe(&argv).ok()?;
        let now = parse_etimes(out.as_bytes());
        let still: Vec<&(u32, u64)> = self
            .handles
            .iter()
            .filter(|(pid, then)| {
                now.get(pid)
                    .is_some_and(|n| n.saturating_add(REUSE_SLACK) >= *then)
            })
            .collect();
        if !still.is_empty() {
            return None;
        }
        Some(format!(
            "{}: all {} gone — {}",
            self.what,
            self.handles.len(),
            self.handles
                .iter()
                .map(|(pid, _)| pid.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    fn describe(&self) -> String {
        format!(
            "{} — process(es) {} leaving on that machine (by pid and age; a reused pid is not \
             the same process)",
            self.what,
            self.handles
                .iter()
                .map(|(pid, _)| pid.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}
