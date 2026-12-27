//! Which Claude Code sessions a process on this box holds right now: Claude Code's own registry
//! first (`claude agents --json --all`), then the environment its children carry.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::is_session_id;

/// Session ids a Claude Code process holds right now on this box. Claude Code's own registry
/// (`claude agents --json --all`) answers first; the environment scan catches a build without it:
/// a process of this uid whose `CLAUDE_CODE_SESSION_ID` names the id and that descends from `claude`.
/// The registry is one config directory's: `config`, or the operator's own when `None`.
pub fn sessions(config: Option<&Path>) -> HashSet<String> {
    let proc_root = Path::new("/proc");
    let mut live = live_in(proc_root);
    if let Some(agents) = claude_agents(config) {
        live.extend(live_from_agents(&agents, |pid| {
            proc_root.join(pid.to_string()).exists()
        }));
    }
    live
}

const AGENTS_PATIENCE: Duration = Duration::from_secs(5);

/// `claude agents --json --all`, or `None` when there is no `claude` here or it does not answer.
fn claude_agents(config: Option<&Path>) -> Option<Value> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("claude");
    // A daemon started from inside a letibot child inherits that child's directory.
    match config {
        Some(dir) => cmd.env("CLAUDE_CONFIG_DIR", dir),
        None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
    };
    let mut child = cmd
        .args(["agents", "--json", "--all"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < AGENTS_PATIENCE => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    serde_json::from_str(&out).ok()
}

/// Which registry rows hold their session: an interactive one whose process is alive, and a
/// background one in any state but a finished one. Unknown states count as live, the safe side
/// for a writer that must never run a second process on a held session.
pub fn live_from_agents(agents: &Value, alive: impl Fn(u32) -> bool) -> HashSet<String> {
    const DONE: &[&str] = &[
        "stopped",
        "completed",
        "done",
        "failed",
        "killed",
        "finished",
    ];
    let mut out = HashSet::new();
    for row in agents.as_array().into_iter().flatten() {
        let Some(id) = row["sessionId"].as_str().filter(|id| is_session_id(id)) else {
            continue;
        };
        let held = match row["pid"].as_u64() {
            Some(pid) => u32::try_from(pid).is_ok_and(&alive),
            None => row["state"]
                .as_str()
                .is_some_and(|state| !DONE.contains(&state)),
        };
        if held {
            out.insert(id.to_string());
        }
    }
    out
}

pub fn live_in(proc_root: &Path) -> HashSet<String> {
    use std::os::unix::fs::MetadataExt;
    let mut out = HashSet::new();
    let Ok(me) = std::fs::metadata(proc_root.join("self")) else {
        return out;
    };
    let uid = me.uid();
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return out;
    };
    let mut parents: HashMap<u32, (u32, String)> = HashMap::new();
    for e in entries.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        if e.metadata().map(|m| m.uid()).ok() != Some(uid) {
            continue;
        }
        let Ok(env) = std::fs::read(e.path().join("environ")) else {
            continue;
        };
        let Some(id) = env
            .split(|b| *b == 0)
            .find_map(|kv| kv.strip_prefix(b"CLAUDE_CODE_SESSION_ID="))
            .and_then(|v| std::str::from_utf8(v).ok())
            .filter(|v| is_session_id(v))
        else {
            continue;
        };
        if out.contains(id) {
            continue;
        }
        if descends_from_claude(proc_root, pid, &mut parents) {
            out.insert(id.to_string());
        }
    }
    out
}

fn descends_from_claude(
    proc_root: &Path,
    pid: u32,
    seen: &mut HashMap<u32, (u32, String)>,
) -> bool {
    let mut at = pid;
    for _ in 0..64 {
        if at <= 1 {
            return false;
        }
        let (ppid, comm) = match seen.get(&at) {
            Some(v) => v.clone(),
            None => {
                let Some(v) = stat_of(proc_root, at) else {
                    return false;
                };
                seen.insert(at, v.clone());
                v
            }
        };
        if comm == "claude" {
            return true;
        }
        at = ppid;
    }
    false
}

/// `(ppid, comm)` from `/proc/<pid>/stat`. The name sits in parentheses and may hold spaces.
fn stat_of(proc_root: &Path, pid: u32) -> Option<(u32, String)> {
    let s = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = s.get(open + 1..close)?.to_string();
    let ppid = s.get(close + 2..)?.split(' ').nth(1)?.parse().ok()?;
    Some((ppid, comm))
}

#[cfg(test)]
mod tests;
