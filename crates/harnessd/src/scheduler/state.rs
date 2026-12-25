//! `<store>/scheduler/state.json` and the request drop box. The coordinator is the only writer of
//! the state; the CLI writes requests, so the two never race on one file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How many outcomes a schedule keeps in the state file. The board and the run dirs keep the rest.
pub const RECENT: usize = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub paused_all: bool,
    /// The engine's last tick, so `ls` can tell a live scheduler from a stopped one.
    #[serde(default)]
    pub beat_ms: u64,
    #[serde(default)]
    pub schedules: BTreeMap<String, Entry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Entry {
    /// The newest slot acted on (fired, skipped or passed while paused).
    #[serde(default)]
    pub last_slot_ms: Option<u64>,
    #[serde(default)]
    pub last_fire_ms: Option<u64>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub running: Option<Running>,
    #[serde(default)]
    pub recent: Vec<Outcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Running {
    pub run: String,
    pub pid: u32,
    /// `/proc/<pid>/stat` start time: a pid with another start is another process.
    pub start: u64,
    pub started_ms: u64,
    pub deadline_ms: u64,
    #[serde(default)]
    pub killed_ms: Option<u64>,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub run: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    /// `ok`, `failed`, `deadline` or `skipped`.
    pub result: String,
    pub said: String,
}

impl Entry {
    pub fn push(&mut self, o: Outcome) {
        self.recent.insert(0, o);
        self.recent.truncate(RECENT);
    }
}

impl State {
    /// A file that does not parse is moved aside and said: a lost state fires nothing retroactively,
    /// since every schedule then starts from now.
    pub fn load(path: &Path) -> (State, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) => return (State::default(), None),
        };
        match serde_json::from_str(&text) {
            Ok(s) => (s, None),
            Err(e) => {
                let aside = path.with_extension(format!("bad-{}", super::now_ms()));
                let _ = std::fs::rename(path, &aside);
                (
                    State::default(),
                    Some(format!(
                        "{} did not parse ({e}); moved to {}",
                        path.display(),
                        aside.display()
                    )),
                )
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        write_atomic(
            path,
            &serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?,
        )
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    Pause,
    Resume,
    Run,
}

/// One CLI request. `target` is a schedule id or `all`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub verb: Verb,
    pub target: String,
    #[serde(default)]
    pub at_ms: u64,
}

/// Drop a request where the engine takes it on its next tick, or on its next start.
pub fn put_request(dir: &Path, req: &Request) -> Result<PathBuf, String> {
    let dir = dir.join("requests");
    let name = format!(
        "{:013}-{}-{}.json",
        req.at_ms,
        std::process::id(),
        req.target.replace('/', "~")
    );
    let path = dir.join(name);
    write_atomic(&path, &serde_json::to_vec(req).map_err(|e| e.to_string())?)?;
    Ok(path)
}

/// Every request waiting, oldest first, each removed as it is read.
pub fn take_requests(dir: &Path) -> Vec<Request> {
    let dir = dir.join("requests");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    names.sort();
    let mut out = Vec::new();
    for p in names {
        if let Ok(text) = std::fs::read_to_string(&p)
            && let Ok(r) = serde_json::from_str::<Request>(&text)
        {
            out.push(r);
        }
        let _ = std::fs::remove_file(&p);
    }
    out
}

/// Requests not yet taken, without taking them: what `ls` shows as pending.
pub fn peek_requests(dir: &Path) -> Vec<Request> {
    let Ok(rd) = std::fs::read_dir(dir.join("requests")) else {
        return Vec::new();
    };
    let mut v: Vec<(PathBuf, Request)> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|p| {
            let r = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            Some((p, r))
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.into_iter().map(|(_, r)| r).collect()
}
