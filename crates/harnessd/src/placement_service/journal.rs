//! The service's half of R735's placement log: it writes a `start` row when a placed start binds to
//! its session and a `move` row when a session is re-placed, and it reads the day files back for
//! what each door has learned. Same salt, same key, same directory as the daemons' rows; a host is
//! named by its `hosts.toml` name, never its address.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use letibot_placement::{Candidate, Placed, Request, Snapshot};
use serde_json::{Map, Value, json};

/// A door's turns are believed once this many were seen: one bad turn is not a broken door.
pub const MIN_TURNS: usize = 5;

/// The turns a fail share is read over, newest last.
pub const FAIL_WINDOW: usize = 50;

/// The decode rates a `tps` is the mean of, as the daemons' own ring keeps.
pub const TPS_WINDOW: usize = 20;

/// Rows read back at most, newest kept: two busy days are well under this.
pub const MAX_ROWS: usize = 50_000;

/// The `fail` words that count against a door. `aborted` is a person's stop, not the door's.
pub const BAD: &[&str] = &["wall", "stalled", "loop-bound", "failed", "length"];

/// What the log says about one door, or one door for one need class.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DoorStats {
    pub tps: Option<f64>,
    pub fail_rate: Option<f64>,
    pub wall_rate: Option<f64>,
    pub turns: usize,
}

/// A start row joined with how its session's next turn ended.
#[derive(Debug, Clone, PartialEq)]
pub struct StartSeen {
    pub ts_ms: u64,
    pub key: String,
    pub need: String,
    pub door: String,
    pub host: String,
    pub decided_by: String,
    /// Rule 9's pick when qwen4 chose another.
    pub ladder: Option<(String, String)>,
    /// `ok`, or the bad `fail` word of the first turn after the start; `None` until one closed.
    pub ended: Option<String>,
}

/// The rolling aggregates the ladder and the watchers read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Learned {
    pub doors: BTreeMap<String, DoorStats>,
    pub by_need: BTreeMap<(String, String), DoorStats>,
    pub starts: Vec<StartSeen>,
    /// Each key's newest turn that ended badly: `(ts_ms, fail word, door)`.
    pub last_bad: BTreeMap<String, (u64, String, String)>,
}

impl Learned {
    /// Fold the learned rates into a snapshot's doors.
    pub fn apply(&self, snap: &mut Snapshot) {
        for d in &mut snap.doors {
            if let Some(s) = self.doors.get(&d.name) {
                d.tps = s.tps.or(d.tps);
                d.fail_rate = s.fail_rate;
            }
            for ((door, need), s) in &self.by_need {
                if door == &d.name
                    && let Some(f) = s.fail_rate
                {
                    d.fail_by_need.insert(need.clone(), f);
                }
            }
        }
    }

    /// The last `n` starts of one need class, newest last, for qwen4's history line.
    pub fn similar(&self, need: &str, n: usize) -> Vec<&StartSeen> {
        let all: Vec<&StartSeen> = self.starts.iter().filter(|s| s.need == need).collect();
        all[all.len().saturating_sub(n)..].to_vec()
    }
}

/// Where rows go and come from.
pub trait Journal: Send + Sync {
    /// The row key of `session`, or `None` with the log off.
    fn key(&self, session: &str) -> Option<String>;
    /// Append one row; nothing with the log off.
    fn write(&self, kind: &str, session: &str, fields: Map<String, Value>);
    /// The rows of the last two days, oldest first.
    fn rows(&self) -> Vec<Value>;
}

impl<T: Journal> Journal for std::sync::Arc<T> {
    fn key(&self, session: &str) -> Option<String> {
        (**self).key(session)
    }
    fn write(&self, kind: &str, session: &str, fields: Map<String, Value>) {
        (**self).write(kind, session, fields)
    }
    fn rows(&self) -> Vec<Value> {
        (**self).rows()
    }
}

/// The log off: nothing written, nothing learned.
pub struct NoJournal;

impl Journal for NoJournal {
    fn key(&self, _: &str) -> Option<String> {
        None
    }
    fn write(&self, _: &str, _: &str, _: Map<String, Value>) {}
    fn rows(&self) -> Vec<Value> {
        Vec::new()
    }
}

/// The box's own log: the salt read once at start, the data directory's `placement/`.
pub struct LogJournal {
    log: crate::placement::Log,
}

impl LogJournal {
    /// `None`, said once, when the salt is missing or not a salt: the service then learns nothing.
    pub fn of_this_box() -> Option<LogJournal> {
        let salt = crate::placement::salt_path()?;
        let salt = match crate::placement::read_salt(&salt) {
            Ok(s) => s,
            Err(off) => {
                eprintln!("harnessd: placement service: {}", off.said());
                return None;
            }
        };
        let dir = crate::placement::log_dir_for(None)?;
        Some(LogJournal::at(salt, dir))
    }

    pub fn at(salt: String, dir: PathBuf) -> LogJournal {
        LogJournal {
            log: crate::placement::Log::new(salt, dir),
        }
    }
}

impl Journal for LogJournal {
    fn key(&self, session: &str) -> Option<String> {
        Some(self.log.key_of(session))
    }

    fn write(&self, kind: &str, session: &str, fields: Map<String, Value>) {
        if let Err(e) = self.log.write(kind, session, fields) {
            eprintln!("harnessd: placement service: a {kind} row did not write ({e})");
        }
    }

    fn rows(&self) -> Vec<Value> {
        read_days(self.log.dir(), crate::placement::now_ms())
    }
}

/// Yesterday's and today's rows, plain or compressed, oldest first.
pub fn read_days(dir: &Path, now_ms: u64) -> Vec<Value> {
    let mut out = Vec::new();
    for day in [
        crate::placement::day_of(now_ms.saturating_sub(86_400_000)),
        crate::placement::day_of(now_ms),
    ] {
        let plain = dir.join(format!("{day}.jsonl"));
        let zst = dir.join(format!("{day}.jsonl.zst"));
        let text = if let Ok(t) = std::fs::read_to_string(&plain) {
            t
        } else if let Ok(f) = std::fs::File::open(&zst) {
            let mut t = String::new();
            let Ok(mut d) = zstd::stream::read::Decoder::new(f) else {
                continue;
            };
            if d.read_to_string(&mut t).is_err() {
                continue;
            }
            t
        } else {
            continue;
        };
        out.extend(
            text.lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok()),
        );
    }
    if out.len() > MAX_ROWS {
        out.drain(..out.len() - MAX_ROWS);
    }
    out.sort_by_key(|r| r["ts_ms"].as_u64().unwrap_or(0));
    out
}

fn bad(fail: Option<&str>) -> bool {
    fail.is_some_and(|f| BAD.contains(&f))
}

fn stats(turns: &[(Option<f64>, Option<String>)]) -> DoorStats {
    let tps: Vec<f64> = turns.iter().filter_map(|t| t.0).collect();
    let tps = tps[tps.len().saturating_sub(TPS_WINDOW)..].to_vec();
    let counted: Vec<&Option<String>> = turns
        .iter()
        .map(|t| &t.1)
        .filter(|f| f.as_deref() != Some("aborted"))
        .collect();
    let counted = &counted[counted.len().saturating_sub(FAIL_WINDOW)..];
    let n = counted.len();
    let share = |pred: &dyn Fn(Option<&str>) -> bool| {
        (n >= MIN_TURNS)
            .then(|| counted.iter().filter(|f| pred(f.as_deref())).count() as f64 / n as f64)
    };
    DoorStats {
        tps: (!tps.is_empty()).then(|| tps.iter().sum::<f64>() / tps.len() as f64),
        fail_rate: share(&|f| bad(f)),
        wall_rate: share(&|f| f == Some("wall")),
        turns: n,
    }
}

/// The aggregates over rows read back, oldest first.
pub fn learn(rows: &[Value]) -> Learned {
    type Turns = Vec<(Option<f64>, Option<String>)>;
    let mut per_door: BTreeMap<String, Turns> = BTreeMap::new();
    let mut per_need: BTreeMap<(String, String), Turns> = BTreeMap::new();
    let mut need_of: BTreeMap<String, String> = BTreeMap::new();
    let mut starts: Vec<StartSeen> = Vec::new();
    let mut open: BTreeMap<String, usize> = BTreeMap::new();
    let mut last_bad = BTreeMap::new();
    for r in rows {
        let key = r["key"].as_str().unwrap_or("").to_string();
        let ts = r["ts_ms"].as_u64().unwrap_or(0);
        let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
        match r["kind"].as_str() {
            Some("start") | Some("move") => {
                need_of.insert(key.clone(), s("need"));
                let ladder = r["ladder"]["door"].as_str().map(|d| {
                    (
                        d.to_string(),
                        r["ladder"]["host"].as_str().unwrap_or("").to_string(),
                    )
                });
                open.insert(key.clone(), starts.len());
                starts.push(StartSeen {
                    ts_ms: ts,
                    key,
                    need: s("need"),
                    door: s("door"),
                    host: s("host"),
                    decided_by: s("decided_by"),
                    ladder,
                    ended: None,
                });
            }
            Some("outcome") => {
                let door = s("door");
                let fail = r["fail"].as_str().map(str::to_string);
                let turn = (r["decode_tps"].as_f64(), fail.clone());
                per_door.entry(door.clone()).or_default().push(turn.clone());
                if let Some(need) = need_of.get(&key) {
                    per_need
                        .entry((door.clone(), need.clone()))
                        .or_default()
                        .push(turn);
                }
                if fail.as_deref() == Some("aborted") {
                    continue;
                }
                if let Some(i) = open.remove(&key) {
                    starts[i].ended = Some(if bad(fail.as_deref()) {
                        fail.clone().unwrap_or_default()
                    } else {
                        "ok".into()
                    });
                }
                if bad(fail.as_deref()) {
                    last_bad.insert(key, (ts, fail.unwrap_or_default(), door));
                }
            }
            _ => {}
        }
    }
    Learned {
        doors: per_door
            .iter()
            .map(|(k, v)| (k.clone(), stats(v)))
            .collect(),
        by_need: per_need
            .iter()
            .map(|(k, v)| (k.clone(), stats(v)))
            .collect(),
        starts,
        last_bad,
    }
}

/// A host as the log names it: its `hosts.toml` name, this box's name for `None`.
pub fn host_word(host: Option<&str>, local: &str) -> String {
    host.unwrap_or(local).to_string()
}

fn pair(c: &Candidate, local: &str) -> Value {
    json!({"door": c.door, "host": host_word(c.host.as_deref(), local)})
}

/// A `start` row's fields. Numbers and operator-given names only.
pub fn start_fields(p: &Placed, req: &Request, local: &str, waited_ms: u64) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert(
        "class".into(),
        json!(match req.needs.priority {
            letibot_placement::Priority::Interactive => "interactive",
            letibot_placement::Priority::Batch => "batch",
        }),
    );
    m.insert("need".into(), json!(req.needs.need_class()));
    m.insert("door".into(), json!(p.door));
    m.insert("host".into(), json!(host_word(p.host.as_deref(), local)));
    m.insert("vm".into(), json!(p.vm));
    m.insert("rule".into(), json!(p.rule.name()));
    m.insert("decided_by".into(), json!(p.decided_by));
    m.insert(
        "candidates".into(),
        Value::Array(p.candidates.iter().map(|c| pair(c, local)).collect()),
    );
    m.insert(
        "ladder".into(),
        p.ladder_pick
            .as_ref()
            .map_or(Value::Null, |c| pair(c, local)),
    );
    m.insert("brain".into(), json!(p.brain));
    m.insert("cargo_jobs".into(), json!(p.cargo_jobs));
    m.insert("waited_ms".into(), json!(waited_ms));
    m
}

/// A `move` row: the start row's fields for the new placement, and where it came from.
pub fn move_fields(
    from: &Placed,
    to: &Placed,
    req: &Request,
    local: &str,
    waited_ms: u64,
) -> Map<String, Value> {
    let mut m = start_fields(to, req, local, waited_ms);
    m.insert("from_door".into(), json!(from.door));
    m.insert(
        "from_host".into(),
        json!(host_word(from.host.as_deref(), local)),
    );
    m
}

/// A recording journal for tests: rows kept in memory, keyed with a fixed salt.
#[derive(Default)]
pub struct MemJournal {
    pub rows: std::sync::Mutex<Vec<Value>>,
    pub seeded: std::sync::Mutex<Vec<Value>>,
}

impl MemJournal {
    pub fn key_of(session: &str) -> String {
        crate::placement::key(&"0".repeat(64), session)
    }
}

impl Journal for MemJournal {
    fn key(&self, session: &str) -> Option<String> {
        Some(MemJournal::key_of(session))
    }

    fn write(&self, kind: &str, session: &str, fields: Map<String, Value>) {
        let mut row = Map::new();
        row.insert("kind".into(), json!(kind));
        row.insert("ts_ms".into(), json!(crate::placement::now_ms()));
        row.insert("key".into(), json!(MemJournal::key_of(session)));
        row.extend(fields);
        self.rows
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Value::Object(row));
    }

    fn rows(&self) -> Vec<Value> {
        let mut all = self
            .seeded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        all.extend(
            self.rows
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .cloned(),
        );
        all.sort_by_key(|r| r["ts_ms"].as_u64().unwrap_or(0));
        all
    }
}

/// Keys whose starts were already scored, so a row is counted once.
pub type Scored = BTreeSet<String>;

#[cfg(test)]
mod tests;
