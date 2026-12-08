//! Finding processes by what they look like, without finding yourself: no shell, `/proc` read
//! in-process, this process, ancestors, pid 1 and the protected set removed first. Handles are
//! (pid, start time); only this user's processes are listed.

#[cfg(not(target_os = "macos"))]
use std::path::Path;
use std::time::Duration;

/// One process, as `/proc` describes it. `start` is `starttime` from `stat`
/// in clock ticks since boot - the half of the handle that survives pid reuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub start: u64,
    pub comm: String,
    pub cmdline: String,
    /// How long ago it started.
    pub age: Duration,
    /// `/proc/<pid>/stat`'s state letter. `Z` is a zombie: dead, and still in
    /// `/proc` until its parent reaps it - which, after a kill from here, may
    /// be never soon. [`alive`] treats it as gone.
    pub state: char,
    /// CPU time consumed so far, user plus system, in clock ticks.
    pub cpu_ticks: u64,
    /// Resident set, in kilobytes.
    pub rss_kb: u64,
}

impl ProcInfo {
    /// CPU consumed over the process's lifetime, as a percentage of one core:
    /// the `top`-shaped number for "what is this box busy with".
    pub fn cpu_percent(&self) -> f64 {
        let secs = self.age.as_secs_f64();
        if secs <= 0.0 {
            return 0.0;
        }
        (self.cpu_ticks as f64 / clock_ticks() as f64) / secs * 100.0
    }
}

impl ProcInfo {
    /// `12345  2h03m  sleep 300` - for a listing.
    pub fn line(&self) -> String {
        format!(
            "{:>7}  {:>8}  {}",
            self.pid,
            age_word(self.age),
            if self.cmdline.is_empty() {
                format!("[{}]", self.comm)
            } else {
                self.cmdline.clone()
            }
        )
    }
}

pub fn age_word(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else if s < 86_400 {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    } else {
        format!("{}d{:02}h", s / 86_400, (s % 86_400) / 3600)
    }
}

/// Read one process. `None` when it is gone or not ours to read. `start` is microseconds since
/// the epoch, compared only with itself as half of the pid's identity.
#[cfg(target_os = "macos")]
pub fn read(pid: u32) -> Option<ProcInfo> {
    let i = super::darwin::info(pid)?;
    let state = match i.status {
        libc::SZOMB => 'Z',
        libc::SRUN => 'R',
        libc::SSTOP => 'T',
        libc::SIDL => 'D',
        _ => 'S',
    };
    let (cpu_ns, rss) = super::darwin::task(pid).unwrap_or((0, 0));
    let now_us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    Some(ProcInfo {
        pid,
        ppid: i.ppid,
        start: i.start_us,
        cmdline: super::darwin::cmdline(pid),
        comm: i.comm,
        age: Duration::from_micros(now_us.saturating_sub(i.start_us)),
        state,
        cpu_ticks: cpu_ns / (1_000_000_000 / clock_ticks().max(1)),
        rss_kb: rss / 1024,
    })
}

#[cfg(not(target_os = "macos"))]
pub fn read(pid: u32) -> Option<ProcInfo> {
    let dir = Path::new("/proc").join(pid.to_string());
    let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
    // `pid (comm) state ppid …` - comm may hold spaces and parens, so split at
    // the LAST `)`.
    let close = stat.rfind(')')?;
    let comm = stat[stat.find('(')? + 1..close].to_string();
    let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    // After `)`: state(0) ppid(1) pgrp session tty tpgid flags minflt cminflt
    // majflt cmajflt utime stime cutime cstime priority nice threads itrealvalue
    // starttime(19)
    let state = rest.first()?.chars().next()?;
    let ppid: u32 = rest.get(1)?.parse().ok()?;
    let start: u64 = rest.get(19)?.parse().ok()?;
    let utime: u64 = rest.get(11).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stime: u64 = rest.get(12).and_then(|v| v.parse().ok()).unwrap_or(0);
    // rss(21) is in pages; a page is 4 KiB on every box this runs on.
    let rss_pages: u64 = rest.get(21).and_then(|v| v.parse().ok()).unwrap_or(0);
    let cmdline = std::fs::read(dir.join("cmdline"))
        .map(|b| {
            b.split(|&c| c == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let age = age_of(start);
    Some(ProcInfo {
        pid,
        ppid,
        start,
        comm,
        cmdline,
        age,
        state,
        cpu_ticks: utime + stime,
        rss_kb: rss_pages * 4,
    })
}

#[cfg(target_os = "macos")]
fn uid_of(pid: u32) -> Option<u32> {
    super::darwin::info(pid).map(|i| i.uid)
}

#[cfg(not(target_os = "macos"))]
fn uid_of(pid: u32) -> Option<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|s| s.parse().ok())
}

pub(crate) fn clock_ticks() -> u64 {
    // SAFETY: sysconf reads a constant.
    let hz = unsafe { libc_sysconf_clk_tck() };
    if hz <= 0 { 100 } else { hz as u64 }
}

// `_SC_CLK_TCK` is 2 on Linux and 3 on macOS - `_SC_CHILD_MAX` there is not it -
// so the constant comes from `libc`, a
// dependency of this crate (for the pty).
unsafe fn libc_sysconf_clk_tck() -> i64 {
    unsafe { libc::sysconf(libc::_SC_CLK_TCK) as i64 }
}

#[cfg(not(target_os = "macos"))]
fn boot_uptime() -> Option<Duration> {
    let up = std::fs::read_to_string("/proc/uptime").ok()?;
    let secs: f64 = up.split_whitespace().next()?.parse().ok()?;
    Some(Duration::from_secs_f64(secs))
}

#[cfg(not(target_os = "macos"))]
fn age_of(start_ticks: u64) -> Duration {
    let Some(up) = boot_uptime() else {
        return Duration::ZERO;
    };
    let started = Duration::from_secs_f64(start_ticks as f64 / clock_ticks() as f64);
    up.saturating_sub(started)
}

/// This process and every ancestor, to the root. What the finder never returns.
pub fn self_and_ancestors() -> Vec<u32> {
    let mut out = Vec::new();
    let mut pid = std::process::id();
    let mut depth = 0;
    while pid > 1 && depth < 64 {
        out.push(pid);
        let Some(p) = read(pid) else { break };
        pid = p.ppid;
        depth += 1;
    }
    out
}

/// The programs that mean a job's work is on ANOTHER machine: the client it is waiting on. A
/// silent job holding one of these is not idle, which is the fact a dead check has to know -
/// measured on a fleet box, three builds were ended as idle while the builds kept running.
const REMOTE_CLIENTS: &[&str] = &[
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "autossh",
    "mosh-client",
    "sshfs",
];

/// Does this command line name one of those? Read from the FIRST word's basename, so
/// `/usr/bin/ssh`, `ssh` and `~/bin/ssh` are one program and `sshfs-daemon` is not.
pub fn remote_client(cmdline: &str) -> bool {
    let Some(first) = cmdline.split_whitespace().next() else {
        return false;
    };
    let name = first.rsplit('/').next().unwrap_or(first);
    REMOTE_CLIENTS.contains(&name)
}

/// Every process of this user whose command line (or comm) contains `pattern`
/// as a substring - minus this process, its ancestors, pid 1 and `exclude`.
/// Case-sensitive: a pattern is a name, and `Sleep` is not `sleep`.
pub fn find(pattern: &str, exclude: &[u32]) -> Vec<ProcInfo> {
    matching(&all(exclude), pattern)
}

/// The rows of `all` whose command line or program name carries `pattern` - the substring
/// [`find`] answers with, over a table read somewhere else (a placed machine's, R452).
pub fn matching(all: &[ProcInfo], pattern: &str) -> Vec<ProcInfo> {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<ProcInfo> = all
        .iter()
        .filter(|p| p.cmdline.contains(pattern) || p.comm.contains(pattern))
        .cloned()
        .collect();
    out.sort_by_key(|p| p.pid);
    out
}

/// Every live process of this user, minus this process, its ancestors, pid 1
/// and `exclude`. The listing `ps` answers questions over; [`find`] is this
/// with a substring.
pub fn all(exclude: &[u32]) -> Vec<ProcInfo> {
    let me = self_and_ancestors();
    // SAFETY: getuid cannot fail.
    let my_uid = unsafe { getuid() };
    #[cfg(target_os = "macos")]
    let pids = super::darwin::pids();
    #[cfg(not(target_os = "macos"))]
    let pids: Vec<u32> = match std::fs::read_dir("/proc") {
        Ok(rd) => rd
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()))
            .collect(),
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for pid in pids {
        if pid <= 1 || me.contains(&pid) || exclude.contains(&pid) {
            continue;
        }
        if uid_of(pid) != Some(my_uid) {
            continue;
        }
        let Some(p) = read(pid) else { continue };
        if p.state == 'Z' {
            continue;
        }
        out.push(p);
    }
    out.sort_by_key(|p| p.pid);
    out
}

/// The process GROUP a pid belongs to, or `None` when it is gone. One file or one syscall:
/// this is called for every process on a poll, so it stays cheap by requirement.
pub fn pgid(pid: u32) -> Option<u32> {
    #[cfg(target_os = "macos")]
    return super::darwin::info(pid).map(|i| i.pgid);
    #[cfg(not(target_os = "macos"))]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = stat.rfind(')')?;
        // After `comm`: state(0) ppid(1) pgrp(2).
        let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        rest.get(2)?.parse().ok()
    }
}

/// Every live process whose process group is one of these. The caller read the groups off its own
/// record, so a pid is included by its group alone: the group number is a pid, and a dead group's
/// number can be a stranger's by now, which is why every caller of this checks the process before
/// it acts (`ProcessGroups::still_ours`).
///
/// A zombie is not returned, on either host - the same skip `darwin::members_of_groups` makes, and
/// for the same reason: a group whose only member is a zombie is a group that has ended, and a
/// caller that waits for the scope to empty would wait for a parent that may never reap it.
pub fn members_of_groups(pgids: &[u32]) -> Vec<u32> {
    if pgids.is_empty() {
        return Vec::new();
    }
    #[cfg(target_os = "macos")]
    return super::darwin::members_of_groups(pgids);
    #[cfg(not(target_os = "macos"))]
    {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir("/proc") else {
            return out;
        };
        for e in rd.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid <= 1 {
                continue;
            }
            // One read of `stat` answers both questions: its state letter and its group.
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some(close) = stat.rfind(')') else {
                continue;
            };
            let mut fields = stat[close + 1..].split_whitespace();
            // state(0) ppid(1) pgrp(2)
            let Some(state) = fields.next() else { continue };
            if state.starts_with('Z') {
                continue;
            }
            let _ = fields.next();
            let Some(group) = fields.next().and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            if pgids.contains(&group) {
                out.push(pid);
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// Is this pid there at all, zombie or not? [`alive`] is the same question with the pid's
/// start time as half of the handle; a caller that has only a pid from a group listing has
/// nothing to compare it to, and asks this.
pub fn alive_pid(pid: u32) -> bool {
    read(pid).is_some_and(|p| p.state != 'Z')
}

/// The kernel's short name of a process, without the command line: what a recorded process is
/// checked against before a signal is sent to a number.
pub fn comm(pid: u32) -> Option<String> {
    #[cfg(target_os = "macos")]
    return super::darwin::info(pid).map(|i| i.comm);
    #[cfg(not(target_os = "macos"))]
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        Some(stat[open + 1..close].to_string())
    }
}

/// What one process is holding in memory, in bytes. This is the number a cap is judged against,
/// so what it means matters: on macOS it is `ri_phys_footprint` (see [`super::darwin::phys_footprint`],
/// which is why it is not the resident set), on Linux `/proc/<pid>/statm`'s resident pages. It is
/// read straight from the one call or one file that answers, not from [`read`]: a cap is polled
/// once a second over every process in a job, and `read` also pulls the command line.
///
/// `None` means it could not be read - the process is gone, or it is a zombie, which has no task
/// left. It is never read as zero: see [`rss_bytes_of`].
pub fn rss_bytes(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    let measure = || -> Option<u64> {
        super::darwin::phys_footprint(pid).or_else(|| super::darwin::task(pid).map(|(_, rss)| rss))
    };
    #[cfg(not(target_os = "macos"))]
    let measure = || -> Option<u64> {
        // size resident shared text lib data dt, in pages.
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
        let resident: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        Some(resident.saturating_mul(PAGE_BYTES))
    };
    measure()
}

/// A page, in bytes: the same 4 KiB assumption `read` makes when it turns `stat`'s rss into kB.
#[cfg(not(target_os = "macos"))]
const PAGE_BYTES: u64 = 4096;

/// The same, summed over a set. `None` when the set is not empty and nothing in it could be read:
/// a job whose memory cannot be measured is not a job measured at zero, and a false zero is the
/// reading that lets a runaway run past the cap that was supposed to end it.
pub fn rss_bytes_of(pids: &[u32]) -> Option<u64> {
    let mut total = 0u64;
    let mut any = false;
    for pid in pids {
        match rss_bytes(*pid) {
            Some(b) => {
                total = total.saturating_add(b);
                any = true;
            }
            None => continue,
        }
    }
    if any {
        Some(total)
    } else if pids.is_empty() {
        Some(0)
    } else {
        None
    }
}

unsafe extern "C" {
    fn getuid() -> u32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Is this exact process - pid AND start time - still there and not a zombie?
pub fn alive(pid: u32, start: u64) -> bool {
    read(pid).is_some_and(|p| p.start == start && p.state != 'Z')
}

/// Whether the process a wait's edge names is still there. An edge with no start time (0) can only
/// be matched on the pid: nobody kept the clock, so requiring it would read every such wait as ended.
pub fn alive_edge(pid: u32, start: u64) -> bool {
    match start {
        0 => read(pid).is_some_and(|p| p.state != 'Z'),
        start => alive(pid, start),
    }
}

/// The signals a caller may send, by name. No numbers: a number is how `-9`
/// gets typed at the wrong thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Term,
    Kill,
    Int,
    Hup,
}

impl Signal {
    pub fn parse(s: &str) -> Option<Signal> {
        match s
            .trim()
            .trim_start_matches("SIG")
            .to_ascii_lowercase()
            .as_str()
        {
            "term" | "terminate" => Some(Signal::Term),
            "kill" => Some(Signal::Kill),
            "int" | "interrupt" => Some(Signal::Int),
            "hup" | "hangup" => Some(Signal::Hup),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Signal::Term => "TERM",
            Signal::Kill => "KILL",
            Signal::Int => "INT",
            Signal::Hup => "HUP",
        }
    }

    pub(crate) fn number(&self) -> i32 {
        match self {
            Signal::Term => 15,
            Signal::Kill => 9,
            Signal::Int => 2,
            Signal::Hup => 1,
        }
    }
}

/// Why a kill was not sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KillRefused {
    /// The pid is not that process any more.
    Gone,
    /// This process or an ancestor. Not a check: the finder never lists these,
    /// so reaching here means a pid was typed by hand.
    Self_,
    Os(String),
}

/// Send `sig` to the exact process. Refuses self and ancestors whatever the
/// caller says, and a pid whose start time no longer matches.
pub fn kill_exact(pid: u32, start: u64, sig: Signal) -> Result<(), KillRefused> {
    if pid <= 1 || self_and_ancestors().contains(&pid) {
        return Err(KillRefused::Self_);
    }
    if !alive(pid, start) {
        return Err(KillRefused::Gone);
    }
    // SAFETY: kill with a real signal to a pid we just confirmed is the process
    // the caller named.
    let rc = unsafe { kill(pid as i32, sig.number()) };
    if rc != 0 {
        return Err(KillRefused::Os(std::io::Error::last_os_error().to_string()));
    }
    Ok(())
}

/// A monitor condition over process handles: fires when every one is gone. The handles come
/// from [`find`] at declaration, or from a pid resolved to its start time there.
#[derive(Debug)]
pub struct ProcessCondition {
    handles: Vec<ProcInfo>,
    what: String,
}

impl ProcessCondition {
    /// Watch these. Empty is refused by the caller, not here: a monitor over
    /// nothing would fire at once and read as news.
    pub fn over(handles: Vec<ProcInfo>, what: impl Into<String>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(ProcessCondition {
            handles,
            what: what.into(),
        })
    }

    pub fn handles(&self) -> &[ProcInfo] {
        &self.handles
    }
}

impl super::monitor::Condition for ProcessCondition {
    fn met(&self) -> Option<String> {
        let still: Vec<&ProcInfo> = self
            .handles
            .iter()
            .filter(|p| alive(p.pid, p.start))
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
                .map(|p| format!("{} ({})", p.pid, p.cmdline))
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    fn describe(&self) -> String {
        format!(
            "{} — process(es) {} leaving (by pid and start time; a reused pid is not the \
             same process)",
            self.what,
            self.handles
                .iter()
                .map(|p| p.pid.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[test]
    fn a_process_condition_fires_when_its_handles_are_gone_not_when_a_pid_is_reused() {
        use super::super::monitor::Condition;
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30; :")
            .arg("letibot-sh")
            .arg("letibot-procs-cond")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let handle = read(child.id()).unwrap();
        let c = ProcessCondition::over(vec![handle.clone()], "the sleeper");
        assert!(c.met().is_none());
        let _ = child.kill();
        let _ = child.wait();
        let why = c.met().unwrap();
        assert!(why.starts_with("the sleeper: all 1 gone"), "{why}");
        // A handle with the right pid and a wrong start time was never that
        // process: gone from the start.
        let stale = ProcInfo {
            start: handle.start + 1,
            ..handle
        };
        assert!(ProcessCondition::over(vec![stale], "x").met().is_some());
    }

    #[test]
    fn the_finder_never_returns_itself_or_an_ancestor_even_on_a_pattern_they_carry() {
        // The test binary's own path carries the crate's name, and so does the `cargo test`
        // that is our ancestor: this must list neither.
        let me = self_and_ancestors();
        assert!(me.contains(&std::process::id()));
        let own_cmdline = read(std::process::id()).unwrap().cmdline;
        assert!(own_cmdline.contains("letibot_tools"), "{own_cmdline}");
        let found = find("letibot_tools", &[]);
        assert!(
            found.iter().all(|p| !me.contains(&p.pid)),
            "found ourselves or an ancestor: {found:?}"
        );
        // And `exclude` removes what the caller names.
        let marker = format!("letibot-procs-excl-{}", std::process::id());
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30; :")
            .arg("letibot-sh")
            .arg(&marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Until the shell's fork has become `sleep`, the child still carries the shell's command
        // line, marker and all: the count settles at one when the exec lands, so it is waited for.
        let started = std::time::Instant::now();
        while find(&marker, &[]).len() != 1 && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(find(&marker, &[]).len(), 1);
        assert!(find(&marker, &[child.id()]).is_empty());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn a_found_child_is_killed_by_its_handle_and_a_stale_handle_is_refused() {
        let marker = format!("letibot-procs-kill-{}", std::process::id());
        // The marker rides as a positional parameter the shell never reads, so
        // it is on the command line and not in the command.
        let mut child = Command::new("sh")
            .arg("-c")
            .arg("sleep 30; :")
            .arg("letibot-sh")
            .arg(&marker)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));
        let found = find(&marker, &[]);
        assert_eq!(found.len(), 1, "{found:?}");
        let p = &found[0];
        assert_eq!(p.pid, child.id());
        assert!(alive(p.pid, p.start));
        kill_exact(p.pid, p.start, Signal::Term).unwrap();
        let _ = child.wait();
        assert!(!alive(p.pid, p.start));
        assert_eq!(
            kill_exact(p.pid, p.start, Signal::Term),
            Err(KillRefused::Gone)
        );
        assert_eq!(
            kill_exact(std::process::id(), 0, Signal::Term),
            Err(KillRefused::Self_)
        );
    }

    #[test]
    fn signals_are_named_not_numbered_in_the_listing() {
        assert_eq!(Signal::parse("SIGKILL"), Some(Signal::Kill));
        assert_eq!(Signal::parse("term"), Some(Signal::Term));
        assert_eq!(Signal::parse("usr1"), None);
        assert_eq!(
            Signal::parse("9"),
            None,
            "a number is how -9 gets typed at the wrong thing"
        );
        assert_eq!(Signal::Kill.as_str(), "KILL");
        assert_eq!(age_word(Duration::from_secs(7384)), "2h03m");
    }
}
